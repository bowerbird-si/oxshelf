<script setup lang="ts">
import { Link } from '@inertiajs/vue3';
import { AlertCircle } from 'lucide-vue-next';
import AuthLayout from '@/layouts/AuthLayout.vue';
import { Button } from '@/components/ui';
import { mountUrl } from '@/lib/utils';

const props = defineProps<{
  pageTitle?: string;
  message?: string;
}>();
</script>

<template>
  <AuthLayout :title="props.pageTitle || 'Connection unavailable'">
    <div class="flex flex-col items-center gap-4 text-center">
      <div class="flex size-11 items-center justify-center rounded-full bg-destructive/10 text-destructive">
        <AlertCircle class="size-5" aria-hidden="true" />
      </div>
      <p class="text-sm text-muted-foreground">
        {{ props.message || 'This MCP authorization request could not be completed.' }}
      </p>
      <Button variant="outline" class="w-full" as-child>
        <Link :href="mountUrl('/')">Return to workspace</Link>
      </Button>
    </div>
  </AuthLayout>
</template>
