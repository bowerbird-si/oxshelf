<script setup lang="ts">
import { computed, ref, watch, type Component } from 'vue';
import { Bell, BellOff, BellRing, Check } from 'lucide-vue-next';
import {
  Button,
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuTrigger,
  Tooltip,
} from '@/components/ui';
import { useToast } from '@/composables/useToast';
import { apiJson } from '@/lib/utils';

/** Notification preference for one page. */
const props = defineProps<{
  pageId: number;
  level: string;
  effective: string;
}>();

const emit = defineEmits<{ change: [level: string, effective: string] }>();

const toast = useToast();
const level = ref(props.level);
const effective = ref(props.effective);
const saving = ref(false);

watch(
  () => [props.level, props.effective] as const,
  ([nextLevel, nextEffective]) => {
    level.value = nextLevel;
    effective.value = nextEffective;
  },
);

const OPTIONS: { key: string; label: string; description: string }[] = [
  { key: 'default', label: 'Default', description: 'Follow the book and your own preferences' },
  { key: 'updates', label: 'Page changes', description: 'When this page is updated' },
  { key: 'comments', label: 'Changes and comments', description: 'Updates, and every new comment' },
  { key: 'ignore', label: 'Ignore', description: 'Never notify me about this page' },
];
const EFFECTIVE_LABELS: Record<string, string> = {
  new: 'new pages',
  updates: 'page changes',
  comments: 'changes and comments',
  ignore: 'ignored',
};

const options = computed(() =>
  level.value === 'new'
    ? [...OPTIONS.slice(0, 1), { key: 'new', label: 'New pages', description: 'When pages are added here' }, ...OPTIONS.slice(1)]
    : OPTIONS,
);
const watching = computed(() => ['new', 'updates', 'comments'].includes(effective.value));
const icon = computed<Component>(() => (effective.value === 'ignore' ? BellOff : watching.value ? BellRing : Bell));
const inherited = computed(() =>
  level.value === 'default' && EFFECTIVE_LABELS[effective.value]
    ? `Currently following the book: ${EFFECTIVE_LABELS[effective.value]}.`
    : '',
);

async function choose(next: string): Promise<void> {
  if (saving.value || next === level.value) return;
  saving.value = true;
  try {
    const result = await apiJson<{ level: string; effective: string }>('/ajax/ui/watches/update', {
      method: 'POST',
      body: { type: 'page', id: props.pageId, level: next },
    });
    level.value = result.level ?? next;
    effective.value = result.effective ?? next;
    emit('change', level.value, effective.value);
    toast.success(
      level.value === 'ignore'
        ? 'Notifications turned off for this page'
        : level.value === 'default'
          ? 'Using your default notifications'
          : 'You are watching this page',
    );
  } catch (error) {
    toast.error(error instanceof Error ? error.message : 'Your watch setting could not be saved.');
  } finally {
    saving.value = false;
  }
}
</script>

<template>
  <DropdownMenu>
    <Tooltip :content="watching ? 'Watching' : 'Watch'">
      <DropdownMenuTrigger as-child>
        <Button
          variant="ghost"
          size="icon-sm"
          :aria-label="watching ? 'Watching this page. Change notifications' : 'Watch this page'"
          :disabled="saving"
        >
          <component :is="icon" :class="watching && 'text-primary'" aria-hidden="true" />
        </Button>
      </DropdownMenuTrigger>
    </Tooltip>
    <DropdownMenuContent align="end" class="w-72">
      <DropdownMenuLabel>Notify me about</DropdownMenuLabel>
      <DropdownMenuItem
        v-for="option in options"
        :key="option.key"
        class="items-start py-2"
        :text-value="option.label"
        @select="choose(option.key)"
      >
        <span class="flex min-w-0 flex-1 flex-col gap-0.5">
          <span class="font-medium">{{ option.label }}</span>
          <span class="text-xs text-muted-foreground">{{ option.description }}</span>
        </span>
        <Check v-if="option.key === level" class="mt-0.5 text-foreground!" aria-hidden="true" />
      </DropdownMenuItem>
      <p v-if="inherited" class="border-t px-2 pt-2 pb-1 text-xs text-muted-foreground">{{ inherited }}</p>
    </DropdownMenuContent>
  </DropdownMenu>
</template>
