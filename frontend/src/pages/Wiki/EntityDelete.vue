<script setup lang="ts">
import { computed, ref } from 'vue';
import { Link, router } from '@inertiajs/vue3';
import { AlertTriangle, Trash2 } from 'lucide-vue-next';
import AppLayout from '@/layouts/AppLayout.vue';
import { Button, Card, CardContent } from '@/components/ui';
import { refreshNavBooks } from '@/components/shell/navTree';
import { mountUrl } from '@/lib/utils';

interface EntityTarget {
  id: number;
  name: string;
  url: string;
}

const props = defineProps<{
  pageTitle?: string;
  entityKind: 'shelf' | 'book' | 'chapter' | 'page';
  shelf?: EntityTarget;
  book?: EntityTarget;
  chapter?: EntityTarget;
  page?: EntityTarget;
}>();

const entity = computed(() => props.page ?? props.chapter ?? props.book ?? props.shelf);
const busy = ref(false);

function confirmDelete(): void {
  if (!entity.value) return;
  busy.value = true;
  router.delete(mountUrl(entity.value.url), {
    onSuccess: () => refreshNavBooks(),
    onFinish: () => {
      busy.value = false;
    },
  });
}
</script>

<template>
  <AppLayout :title="props.pageTitle || `Delete ${props.entityKind}`">
    <div class="mx-auto max-w-lg py-6">
      <Card v-if="entity">
        <CardContent class="flex flex-col gap-5 p-6">
          <div class="flex items-start gap-3.5">
            <div class="flex size-10 shrink-0 items-center justify-center rounded-full bg-destructive/10 text-destructive">
              <AlertTriangle class="size-5" aria-hidden="true" />
            </div>
            <div>
              <h1 class="text-lg font-semibold text-foreground">
                Delete {{ props.entityKind }} “{{ entity.name }}”?
              </h1>
              <p class="mt-1.5 text-sm leading-relaxed text-muted-foreground">
                This {{ props.entityKind }} will be moved to the recycle bin where administrators can restore or permanently purge it.
              </p>
            </div>
          </div>

          <div class="flex items-center justify-end gap-2 border-t pt-4">
            <Button variant="outline" as-child>
              <Link :href="mountUrl(entity.url)">Cancel</Link>
            </Button>
            <Button variant="destructive" :loading="busy" @click="confirmDelete">
              <Trash2 class="size-4" aria-hidden="true" />
              Delete {{ props.entityKind }}
            </Button>
          </div>
        </CardContent>
      </Card>
    </div>
  </AppLayout>
</template>
