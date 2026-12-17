<script setup lang="ts">
import { computed, ref } from 'vue';
import { Code2, Download, ExternalLink, Search } from 'lucide-vue-next';
import AppLayout from '@/layouts/AppLayout.vue';
import { Badge, Button, Card, CardContent, CardHeader, CardTitle, Input } from '@/components/ui';
import { mountUrl } from '@/lib/utils';

interface ApiEndpoint {
  name: string;
  method: string;
  uri: string;
  url: string;
  description?: string;
  paragraphs?: string[];
  parameters_label?: string;
}

interface ApiGroup {
  name: string;
  model_description?: string;
  endpoints: ApiEndpoint[];
}

const props = defineProps<{
  pageTitle?: string;
  app_name?: string;
  api_default_item_count?: number;
  api_max_item_count?: number;
  groups: ApiGroup[];
}>();

const filter = ref('');

const filteredGroups = computed(() => {
  const q = filter.value.trim().toLowerCase();
  if (!q) return props.groups;
  return props.groups
    .map((group) => ({
      ...group,
      endpoints: group.endpoints.filter((ep) =>
        `${group.name} ${ep.name} ${ep.method} ${ep.uri} ${ep.description ?? ''}`
          .toLowerCase()
          .includes(q),
      ),
    }))
    .filter((group) => group.endpoints.length > 0);
});

function methodVariant(method: string): 'default' | 'success' | 'warning' | 'destructive' | 'secondary' {
  switch (method.toUpperCase()) {
    case 'GET':
      return 'secondary';
    case 'POST':
      return 'success';
    case 'PUT':
    case 'PATCH':
      return 'warning';
    case 'DELETE':
      return 'destructive';
    default:
      return 'default';
  }
}
</script>

<template>
  <AppLayout :title="props.pageTitle || 'API Documentation'">
    <template #actions>
      <Button variant="outline" size="sm" as-child>
        <a :href="mountUrl('/api/docs/download?format=json')">
          <Download class="size-3.5" aria-hidden="true" />
          JSON Spec
        </a>
      </Button>
      <Button size="sm" as-child>
        <a :href="mountUrl('/api/reference')">
          <ExternalLink class="size-3.5" aria-hidden="true" />
          Interactive Reference
        </a>
      </Button>
    </template>

    <div class="flex flex-col gap-6">
      <div class="flex flex-col gap-3 sm:flex-row sm:items-end sm:justify-between">
        <div>
          <div class="flex items-center gap-2">
            <Code2 class="size-5 text-primary" aria-hidden="true" />
            <h1 class="text-2xl font-semibold tracking-[-0.025em]">API Documentation</h1>
          </div>
          <p class="mt-1 text-sm text-muted-foreground">
            Authenticate with <code class="rounded bg-muted px-1.5 py-0.5 font-mono text-xs">Authorization: Token &lt;id&gt;:&lt;secret&gt;</code>.
            Default list size: {{ props.api_default_item_count ?? 100 }} (max {{ props.api_max_item_count ?? 500 }}).
          </p>
        </div>

        <div class="relative w-full sm:w-64">
          <Search
            class="pointer-events-none absolute top-1/2 left-2.5 size-3.5 -translate-y-1/2 text-muted-foreground"
            aria-hidden="true"
          />
          <Input v-model="filter" type="search" placeholder="Filter endpoints…" class="h-8 pl-8 text-xs" />
        </div>
      </div>

      <div class="flex flex-col gap-6">
        <Card v-for="group in filteredGroups" :key="group.name">
          <CardHeader class="border-b pb-3">
            <CardTitle class="text-base capitalize">{{ group.name.replace(/-/g, ' ') }}</CardTitle>
            <p v-if="group.model_description" class="text-xs text-muted-foreground">
              {{ group.model_description }}
            </p>
          </CardHeader>
          <CardContent class="divide-y p-0">
            <div
              v-for="ep in group.endpoints"
              :key="`${ep.method}-${ep.uri}`"
              class="flex flex-col gap-1.5 px-5 py-3.5"
            >
              <div class="flex flex-wrap items-center gap-2.5">
                <Badge :variant="methodVariant(ep.method)" size="sm" class="font-mono uppercase">
                  {{ ep.method }}
                </Badge>
                <code class="font-mono text-xs font-medium text-foreground">/{{ ep.uri }}</code>
                <span class="text-xs text-muted-foreground">— {{ ep.name }}</span>
              </div>
              <p v-if="ep.paragraphs?.length" class="text-xs leading-relaxed text-muted-foreground">
                {{ ep.paragraphs[0] }}
              </p>
            </div>
          </CardContent>
        </Card>
      </div>
    </div>
  </AppLayout>
</template>
