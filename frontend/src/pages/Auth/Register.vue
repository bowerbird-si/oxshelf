<script setup lang="ts">
import { computed } from 'vue';
import { Link, useForm } from '@inertiajs/vue3';
import { UserPlus } from 'lucide-vue-next';
import AuthLayout from '@/layouts/AuthLayout.vue';
import { Button, Input, Label, Separator } from '@/components/ui';
import { useAuth } from '@/composables/useAuth';
import { mountUrl } from '@/lib/utils';

const props = defineProps<{
  pageTitle?: string;
  social_drivers?: Record<string, string>;
  old?: Record<string, string>;
}>();

const { app } = useAuth();
const socialEntries = computed(() => Object.entries(props.social_drivers ?? {}));

const form = useForm({
  name: props.old?.name ?? '',
  email: props.old?.email ?? '',
  password: '',
});

function submit(): void {
  form.post(mountUrl('/register'), {
    onFinish: () => form.reset('password'),
  });
}
</script>

<template>
  <AuthLayout
    :title="props.pageTitle || 'Create an account'"
    :description="`Join ${app?.name || 'OxShelf'}`"
  >
    <div class="flex flex-col gap-5">
      <form class="flex flex-col gap-4" @submit.prevent="submit">
        <div class="flex flex-col gap-1.5">
          <Label for="name">Name</Label>
          <Input
            id="name"
            v-model="form.name"
            name="name"
            type="text"
            autocomplete="name"
            required
            autofocus
            :invalid="Boolean(form.errors.name)"
          />
          <p v-if="form.errors.name" class="text-xs text-destructive">{{ form.errors.name }}</p>
        </div>

        <div class="flex flex-col gap-1.5">
          <Label for="email">Email</Label>
          <Input
            id="email"
            v-model="form.email"
            name="email"
            type="email"
            autocomplete="email"
            required
            :invalid="Boolean(form.errors.email)"
          />
          <p v-if="form.errors.email" class="text-xs text-destructive">{{ form.errors.email }}</p>
        </div>

        <div class="flex flex-col gap-1.5">
          <Label for="password">Password</Label>
          <Input
            id="password"
            v-model="form.password"
            name="password"
            type="password"
            autocomplete="new-password"
            required
            :invalid="Boolean(form.errors.password)"
          />
          <p v-if="form.errors.password" class="text-xs text-destructive">{{ form.errors.password }}</p>
        </div>

        <Button type="submit" class="w-full" :loading="form.processing">
          <UserPlus class="size-4" aria-hidden="true" />
          Create account
        </Button>
      </form>

      <template v-if="socialEntries.length > 0">
        <div class="relative flex items-center justify-center">
          <Separator />
          <span class="bg-card px-2.5 text-xs text-muted-foreground">or sign up with</span>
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
            <a :href="mountUrl(`/register/service/${driver}`)">
              Continue with {{ label }}
            </a>
          </Button>
        </div>
      </template>
    </div>

    <template #footer>
      Already have an account?
      <Link :href="mountUrl('/login')">Sign in</Link>
    </template>
  </AuthLayout>
</template>
