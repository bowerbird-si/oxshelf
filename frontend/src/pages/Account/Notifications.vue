<script setup lang="ts">
import { Link, useForm } from '@inertiajs/vue3';
import { Bell, Save } from 'lucide-vue-next';
import AccountLayout from '@/layouts/AccountLayout.vue';
import {
  Badge,
  Button,
  Card,
  CardContent,
  CardHeader,
  CardTitle,
  Checkbox,
  Label,
  Select,
} from '@/components/ui';
import { mountUrl } from '@/lib/utils';

interface WatchEntry {
  watchable?: { name?: string; type?: string; url?: string | null };
  ignoring?: boolean;
  level_name?: string;
}

const props = defineProps<{
  pageTitle?: string;
  preferences?: Record<string, boolean>;
  digest_cadence?: string;
  watches?: WatchEntry[];
}>();

const form = useForm({
  'own-page-changes': Boolean(
    props.preferences?.['notify_on_own_page_changes'] ?? props.preferences?.['own-page-changes'],
  ),
  'own-page-comments': Boolean(
    props.preferences?.['notify_on_own_page_comments'] ?? props.preferences?.['own-page-comments'],
  ),
  'comment-replies': Boolean(
    props.preferences?.['notify_on_comment_replies'] ?? props.preferences?.['comment-replies'],
  ),
  digest_cadence: props.digest_cadence || 'immediate',
});

const cadenceOptions = [
  { value: 'immediate', label: 'Immediate email notifications' },
  { value: 'hourly', label: 'Hourly digest' },
  { value: 'daily', label: 'Daily digest' },
];

function submit(): void {
  const payload = form.transform((d) => ({
    'preferences[own-page-changes]': d['own-page-changes'] ? 'true' : 'false',
    'preferences[own-page-comments]': d['own-page-comments'] ? 'true' : 'false',
    'preferences[comment-replies]': d['comment-replies'] ? 'true' : 'false',
    digest_cadence: d.digest_cadence,
  }));
  payload.put(mountUrl('/my-account/notifications'));
}
</script>

<template>
  <AccountLayout
    active="notifications"
    :title="props.pageTitle || 'Notification Preferences'"
    description="Control when OxShelf emails you about page updates, comments, and watched books."
  >
    <div class="flex flex-col gap-6">
      <form class="flex flex-col gap-6" @submit.prevent="submit">
        <Card>
          <CardHeader><CardTitle class="text-base">Email triggers</CardTitle></CardHeader>
          <CardContent class="flex flex-col gap-4">
            <label class="flex items-start gap-3 text-sm">
              <Checkbox v-model="form['own-page-changes']" class="mt-0.5" />
              <span>
                <span class="block font-medium text-foreground">Updates to my pages</span>
                <span class="text-xs text-muted-foreground">Notify me when someone edits a page I created or own.</span>
              </span>
            </label>

            <label class="flex items-start gap-3 text-sm">
              <Checkbox v-model="form['own-page-comments']" class="mt-0.5" />
              <span>
                <span class="block font-medium text-foreground">Comments on my pages</span>
                <span class="text-xs text-muted-foreground">Notify me when new comments are posted on my pages.</span>
              </span>
            </label>

            <label class="flex items-start gap-3 text-sm">
              <Checkbox v-model="form['comment-replies']" class="mt-0.5" />
              <span>
                <span class="block font-medium text-foreground">Replies to my comments</span>
                <span class="text-xs text-muted-foreground">Notify me when someone replies in a thread I participated in.</span>
              </span>
            </label>

            <div class="mt-2 flex max-w-xs flex-col gap-1.5 border-t pt-4">
              <Label for="digest-cadence">Watch digest cadence</Label>
              <Select id="digest-cadence" v-model="form.digest_cadence" :options="cadenceOptions" />
            </div>
          </CardContent>
        </Card>

        <div class="flex justify-end">
          <Button type="submit" :loading="form.processing">
            <Save class="size-4" aria-hidden="true" />
            Save preferences
          </Button>
        </div>
      </form>

      <Card>
        <CardHeader>
          <CardTitle class="flex items-center gap-2 text-base">
            <Bell class="size-4 text-muted-foreground" aria-hidden="true" />
            Active watches
          </CardTitle>
        </CardHeader>
        <CardContent>
          <div v-if="props.watches?.length" class="divide-y rounded-md border">
            <div
              v-for="(w, idx) in props.watches"
              :key="idx"
              class="flex items-center justify-between gap-3 px-4 py-2.5 text-sm"
            >
              <Link
                v-if="w.watchable?.url"
                :href="mountUrl(w.watchable.url)"
                class="truncate font-medium hover:text-primary hover:underline"
              >
                {{ w.watchable.name }}
              </Link>
              <span v-else class="truncate font-medium">{{ w.watchable?.name || 'Watched item' }}</span>
              <Badge :variant="w.ignoring ? 'outline' : 'secondary'" size="sm">
                {{ w.level_name || 'Watching' }}
              </Badge>
            </div>
          </div>
          <p v-else class="text-sm text-muted-foreground">You are not explicitly watching any books, chapters, or pages.</p>
        </CardContent>
      </Card>
    </div>
  </AccountLayout>
</template>
