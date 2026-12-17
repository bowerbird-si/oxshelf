<script setup lang="ts">
import { Link } from '@inertiajs/vue3';
import { Activity, BookOpen, FileText, FolderClosed, FolderOpen } from 'lucide-vue-next';
import AppLayout from '@/layouts/AppLayout.vue';
import { Avatar, Badge, Card, CardContent, CardHeader, CardTitle, EmptyState } from '@/components/ui';
import { mountUrl } from '@/lib/utils';

interface ProfileUser {
  id: number;
  name: string;
  slug: string;
  avatar_url?: string | null;
  created_at_relative?: string;
}

interface RecentEntity {
  id: number;
  name: string;
  url: string;
  updated_at_relative?: string;
}

interface ActivityItem {
  text?: string;
  detail?: string;
  type?: string;
  created_at_relative?: string;
  entity?: { name?: string; url?: string } | null;
}

const props = defineProps<{
  pageTitle?: string;
  user: ProfileUser;
  asset_counts?: { books?: number; chapters?: number; pages?: number; shelves?: number };
  recently_created?: {
    books?: RecentEntity[];
    chapters?: RecentEntity[];
    pages?: RecentEntity[];
  };
  activity?: ActivityItem[];
}>();
</script>

<template>
  <AppLayout :title="props.pageTitle || props.user.name">
    <div class="mx-auto flex w-full max-w-4xl flex-col gap-6">
      <Card>
        <CardContent class="flex flex-col items-start gap-4 p-6 sm:flex-row sm:items-center sm:justify-between">
          <div class="flex items-center gap-4">
            <Avatar :src="props.user.avatar_url" :name="props.user.name" :hue="props.user.id % 6" size="xl" />
            <div>
              <h1 class="text-2xl font-semibold tracking-[-0.025em]">{{ props.user.name }}</h1>
              <p v-if="props.user.created_at_relative" class="mt-0.5 text-xs text-muted-foreground">
                Member since {{ props.user.created_at_relative }}
              </p>
            </div>
          </div>

          <div class="flex flex-wrap gap-2">
            <Badge variant="secondary" class="gap-1.5">
              <BookOpen class="size-3" aria-hidden="true" />
              {{ props.asset_counts?.books ?? 0 }} books
            </Badge>
            <Badge variant="secondary" class="gap-1.5">
              <FolderClosed class="size-3" aria-hidden="true" />
              {{ props.asset_counts?.chapters ?? 0 }} chapters
            </Badge>
            <Badge variant="secondary" class="gap-1.5">
              <FileText class="size-3" aria-hidden="true" />
              {{ props.asset_counts?.pages ?? 0 }} pages
            </Badge>
          </div>
        </CardContent>
      </Card>

      <div class="grid grid-cols-1 gap-6 lg:grid-cols-2">
        <Card>
          <CardHeader class="pb-3">
            <CardTitle class="flex items-center gap-2 text-sm">
              <FolderOpen class="size-4 text-muted-foreground" aria-hidden="true" />
              Recently created pages
            </CardTitle>
          </CardHeader>
          <CardContent class="pt-0">
            <div v-if="props.recently_created?.pages?.length" class="divide-y divide-border/60">
              <Link
                v-for="item in props.recently_created.pages"
                :key="item.id"
                :href="mountUrl(item.url)"
                class="flex items-center justify-between gap-2 py-2.5 text-sm hover:text-primary"
              >
                <span class="truncate font-medium">{{ item.name }}</span>
                <span class="shrink-0 text-xs text-muted-foreground">{{ item.updated_at_relative }}</span>
              </Link>
            </div>
            <EmptyState
              v-else
              variant="plain"
              size="sm"
              :icon="FileText"
              title="No pages created yet"
            />
          </CardContent>
        </Card>

        <Card>
          <CardHeader class="pb-3">
            <CardTitle class="flex items-center gap-2 text-sm">
              <Activity class="size-4 text-muted-foreground" aria-hidden="true" />
              Recent activity
            </CardTitle>
          </CardHeader>
          <CardContent class="pt-0">
            <div v-if="props.activity?.length" class="divide-y divide-border/60">
              <div
                v-for="(act, idx) in props.activity"
                :key="idx"
                class="flex items-start justify-between gap-3 py-2.5 text-xs"
              >
                <div class="min-w-0">
                  <span class="text-foreground">{{ act.text || act.type }}</span>
                  <Link
                    v-if="act.entity?.url"
                    :href="mountUrl(act.entity.url)"
                    class="ml-1 font-medium text-link hover:underline"
                  >
                    {{ act.entity.name }}
                  </Link>
                  <span v-else-if="act.detail" class="ml-1 text-muted-foreground">{{ act.detail }}</span>
                </div>
                <span class="shrink-0 text-muted-foreground">{{ act.created_at_relative }}</span>
              </div>
            </div>
            <EmptyState
              v-else
              variant="plain"
              size="sm"
              :icon="Activity"
              title="No recent activity"
            />
          </CardContent>
        </Card>
      </div>
    </div>
  </AppLayout>
</template>
