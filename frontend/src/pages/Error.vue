<script setup lang="ts">
import { computed } from 'vue';
import { Link } from '@inertiajs/vue3';
import { ArrowLeft, Home, ShieldAlert } from 'lucide-vue-next';
import AuthLayout from '@/layouts/AuthLayout.vue';
import { Badge, Button } from '@/components/ui';
import { mountUrl } from '@/lib/utils';

const props = defineProps<{
  statusCode?: string | number;
  message?: string;
  pageTitle?: string;
}>();

const code = computed(() => String(props.statusCode || '404'));

const heading = computed(() => {
  switch (code.value) {
    case '403':
      return 'Access denied';
    case '500':
      return 'Something went wrong';
    default:
      return 'Page not found';
  }
});

const description = computed(() => {
  if (props.message) return props.message;
  switch (code.value) {
    case '403':
      return 'You do not have permission to view this resource.';
    case '500':
      return 'An unexpected error occurred while processing your request.';
    default:
      return 'The page or resource you requested could not be found.';
  }
});

function goBack(): void {
  window.history.back();
}
</script>

<template>
  <AuthLayout :title="props.pageTitle || heading">
    <div class="flex flex-col items-center gap-4 text-center">
      <div class="flex size-12 items-center justify-center rounded-full bg-muted text-muted-foreground">
        <ShieldAlert class="size-6" aria-hidden="true" />
      </div>
      <Badge variant="outline" class="font-mono">{{ code }}</Badge>
      <p class="text-sm leading-relaxed text-muted-foreground">{{ description }}</p>
      <div class="mt-2 flex w-full items-center gap-2">
        <Button variant="outline" class="flex-1" type="button" @click="goBack">
          <ArrowLeft class="size-4" aria-hidden="true" />
          Go back
        </Button>
        <Button class="flex-1" as-child>
          <Link :href="mountUrl('/')">
            <Home class="size-4" aria-hidden="true" />
            Home
          </Link>
        </Button>
      </div>
    </div>
  </AuthLayout>
</template>
