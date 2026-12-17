<script setup lang="ts">
import { computed, ref } from 'vue';
import { Link, router, useForm } from '@inertiajs/vue3';
import { ArrowLeft, Save, Trash2 } from 'lucide-vue-next';
import SettingsLayout from '@/layouts/SettingsLayout.vue';
import {
  Button,
  Card,
  CardContent,
  CardHeader,
  CardTitle,
  Checkbox,
  Input,
  Label,
  Select,
  Switch,
  Textarea,
} from '@/components/ui';
import { mountUrl } from '@/lib/utils';

interface RoleModel {
  id?: number;
  display_name?: string;
  description?: string;
  external_auth_id?: string;
  mfa_enforced?: boolean;
  system_name?: string;
  permissions?: Array<string | { name: string }>;
}

const props = defineProps<{
  pageTitle?: string;
  action?: 'create' | 'edit' | 'delete';
  role?: RoleModel;
  roles?: Array<{ id: number; display_name: string }>;
}>();

const isEdit = computed(() => props.action === 'edit' && Boolean(props.role?.id));
const deleting = ref(false);
const migrateRoleId = ref<string | null>(null);

const initialPerms = new Set<string>(
  (props.role?.permissions ?? []).map((p) => (typeof p === 'string' ? p : p.name)),
);
const granted = ref<string[]>(Array.from(initialPerms));

const form = useForm({
  display_name: props.role?.display_name ?? '',
  description: props.role?.description ?? '',
  external_auth_id: props.role?.external_auth_id ?? '',
  mfa_enforced: Boolean(props.role?.mfa_enforced),
});

const systemPerms = [
  { key: 'settings-manage', label: 'Manage app settings & webhooks' },
  { key: 'users-manage', label: 'Manage users' },
  { key: 'user-roles-manage', label: 'Manage roles & permissions' },
  { key: 'restrictions-manage-all', label: 'Manage entity permissions & recycle bin' },
  { key: 'templates-manage', label: 'Manage page templates' },
  { key: 'access-api', label: 'Access REST API & tokens' },
  { key: 'access-mcp', label: 'Access MCP server' },
  { key: 'content-export', label: 'Export content (PDF/MD/ZIP)' },
  { key: 'content-import', label: 'Import portable ZIP archives' },
  { key: 'receive-notifications', label: 'Receive email notifications' },
  { key: 'editor-change', label: 'Switch page editor mode' },
  { key: 'image-create-all', label: 'Upload gallery images' },
  { key: 'image-update-own', label: 'Edit own images' },
  { key: 'image-update-all', label: 'Edit all images' },
  { key: 'image-delete-own', label: 'Delete own images' },
  { key: 'image-delete-all', label: 'Delete all images' },
  { key: 'attachment-create-all', label: 'Upload attachments' },
  { key: 'attachment-update-own', label: 'Edit own attachments' },
  { key: 'attachment-update-all', label: 'Edit all attachments' },
  { key: 'attachment-delete-own', label: 'Delete own attachments' },
  { key: 'attachment-delete-all', label: 'Delete all attachments' },
  { key: 'comment-create-all', label: 'Post comments' },
  { key: 'comment-update-own', label: 'Edit own comments' },
  { key: 'comment-update-all', label: 'Edit all comments' },
  { key: 'comment-delete-own', label: 'Delete own comments' },
  { key: 'comment-delete-all', label: 'Delete all comments' },
  { key: 'revision-view-all', label: 'View page revisions' },
];

const assetTypes = [
  { prefix: 'bookshelf', label: 'Shelves' },
  { prefix: 'book', label: 'Books' },
  { prefix: 'chapter', label: 'Chapters' },
  { prefix: 'page', label: 'Pages' },
];

const assetActions = ['view-all', 'view-own', 'create-all', 'create-own', 'update-all', 'update-own', 'delete-all', 'delete-own'];

function togglePerm(key: string, checked: boolean | 'indeterminate'): void {
  if (checked === true) {
    if (!granted.value.includes(key)) granted.value = [...granted.value, key];
  } else {
    granted.value = granted.value.filter((k) => k !== key);
  }
}

function submit(): void {
  const payload = form.transform((d) => {
    const out: Record<string, string> = {
      display_name: d.display_name,
      description: d.description,
      external_auth_id: d.external_auth_id,
      mfa_enforced: d.mfa_enforced ? 'true' : 'false',
    };
    for (const perm of granted.value) {
      out[`permissions[${perm}]`] = 'true';
    }
    return out;
  });

  if (isEdit.value && props.role?.id) {
    payload.put(mountUrl(`/settings/roles/${props.role.id}`));
  } else {
    payload.post(mountUrl('/settings/roles/new'));
  }
}

function confirmDelete(): void {
  if (!props.role?.id) return;
  deleting.value = true;
  router.delete(mountUrl(`/settings/roles/${props.role.id}`), {
    data: migrateRoleId.value ? { migrate_role_id: migrateRoleId.value } : {},
    onFinish: () => {
      deleting.value = false;
    },
  });
}

const migrateOptions = computed(() =>
  (props.roles ?? []).map((r) => ({ value: String(r.id), label: r.display_name })),
);
</script>

<template>
  <SettingsLayout
    active="roles"
    :title="props.pageTitle || (isEdit ? 'Edit Role' : 'Create Role')"
    description="Configure granular system and content permissions for this role."
    wide
  >
    <div class="flex flex-col gap-5">
      <div>
        <Button variant="ghost" size="sm" as-child>
          <Link :href="mountUrl('/settings/roles')">
            <ArrowLeft class="size-3.5" aria-hidden="true" />
            All roles
          </Link>
        </Button>
      </div>

      <!-- Delete confirm -->
      <Card v-if="props.action === 'delete' && props.role" class="border-destructive/35">
        <CardHeader><CardTitle class="text-base">Delete role “{{ props.role.display_name }}”?</CardTitle></CardHeader>
        <CardContent class="flex flex-col gap-4">
          <div v-if="migrateOptions.length > 0" class="flex max-w-sm flex-col gap-1.5">
            <Label>Migrate existing users to (optional)</Label>
            <Select v-model="migrateRoleId" :options="migrateOptions" placeholder="Do not migrate" />
          </div>
          <div class="flex justify-end gap-2">
            <Button variant="outline" as-child>
              <Link :href="mountUrl(`/settings/roles/${props.role.id}`)">Cancel</Link>
            </Button>
            <Button variant="destructive" :loading="deleting" @click="confirmDelete">
              <Trash2 class="size-4" aria-hidden="true" />
              Delete role
            </Button>
          </div>
        </CardContent>
      </Card>

      <!-- Create / Edit -->
      <form v-else class="flex flex-col gap-6" @submit.prevent="submit">
        <Card>
          <CardHeader><CardTitle class="text-base">Role details</CardTitle></CardHeader>
          <CardContent class="flex flex-col gap-4">
            <div class="grid grid-cols-1 gap-4 sm:grid-cols-2">
              <div class="flex flex-col gap-1.5">
                <Label for="r-name">Display name</Label>
                <Input id="r-name" v-model="form.display_name" required autofocus :invalid="Boolean(form.errors.display_name)" />
                <p v-if="form.errors.display_name" class="text-xs text-destructive">{{ form.errors.display_name }}</p>
              </div>
              <div class="flex flex-col gap-1.5">
                <Label for="r-ext">External Auth IDs (optional)</Label>
                <Input id="r-ext" v-model="form.external_auth_id" placeholder="Comma-separated LDAP/OIDC/SAML group names" />
              </div>
            </div>
            <div class="flex flex-col gap-1.5">
              <Label for="r-desc">Description</Label>
              <Textarea id="r-desc" v-model="form.description" />
            </div>
            <div class="flex items-center justify-between border-t pt-4">
              <div>
                <div class="text-sm font-medium">Require Multi-Factor Authentication</div>
                <p class="text-xs text-muted-foreground">Members with this role must configure MFA before accessing the workspace.</p>
              </div>
              <Switch v-model="form.mfa_enforced" />
            </div>
          </CardContent>
        </Card>

        <Card>
          <CardHeader><CardTitle class="text-base">Content permissions</CardTitle></CardHeader>
          <CardContent class="overflow-x-auto">
            <table class="w-full text-xs">
              <thead>
                <tr class="border-b text-muted-foreground">
                  <th class="py-2 pr-3 text-left font-medium">Asset</th>
                  <th v-for="act in assetActions" :key="act" class="px-2 py-2 text-center font-medium">
                    {{ act.replace('-', ' ') }}
                  </th>
                </tr>
              </thead>
              <tbody class="divide-y">
                <tr v-for="asset in assetTypes" :key="asset.prefix">
                  <td class="py-2.5 pr-3 font-medium text-foreground">{{ asset.label }}</td>
                  <td v-for="act in assetActions" :key="act" class="px-2 py-2.5 text-center">
                    <Checkbox
                      :model-value="granted.includes(`${asset.prefix}-${act}`)"
                      @update:model-value="(val) => togglePerm(`${asset.prefix}-${act}`, val)"
                    />
                  </td>
                </tr>
              </tbody>
            </table>
          </CardContent>
        </Card>

        <Card>
          <CardHeader><CardTitle class="text-base">System &amp; feature permissions</CardTitle></CardHeader>
          <CardContent class="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
            <label
              v-for="p in systemPerms"
              :key="p.key"
              class="flex cursor-pointer items-center gap-2.5 rounded-md border px-3 py-2 text-xs hover:bg-muted/40"
            >
              <Checkbox
                :model-value="granted.includes(p.key)"
                @update:model-value="(val) => togglePerm(p.key, val)"
              />
              <span>{{ p.label }}</span>
            </label>
          </CardContent>
        </Card>

        <div class="flex items-center justify-between">
          <Button
            v-if="isEdit && props.role?.id && !props.role.system_name"
            variant="ghost"
            size="sm"
            class="text-destructive hover:text-destructive"
            as-child
          >
            <Link :href="mountUrl(`/settings/roles/delete/${props.role.id}`)">
              <Trash2 class="size-3.5" aria-hidden="true" />
              Delete role
            </Link>
          </Button>
          <div v-else />
          <Button type="submit" :loading="form.processing">
            <Save class="size-4" aria-hidden="true" />
            {{ isEdit ? 'Save role' : 'Create role' }}
          </Button>
        </div>
      </form>
    </div>
  </SettingsLayout>
</template>
