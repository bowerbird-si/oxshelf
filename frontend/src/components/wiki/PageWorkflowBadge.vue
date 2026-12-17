<script setup lang="ts">
import { computed, ref, watch } from 'vue';
import { Check, ChevronDown, CircleDashed } from 'lucide-vue-next';
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from '@/components/ui';
import { useToast } from '@/composables/useToast';
import { apiJson, cn } from '@/lib/utils';
import { STATUS_LABELS, statusTone, type PageWorkflow } from './types';

/** The page's workflow status as a pill; editors change it from the menu. */
const props = defineProps<{
  pageId: number;
  workflow: PageWorkflow;
}>();

const emit = defineEmits<{ change: [status: string, label: string] }>();

const toast = useToast();
const status = ref(props.workflow.status);
const label = ref(props.workflow.label);
const saving = ref(false);

watch(
  () => [props.workflow.status, props.workflow.label] as const,
  ([nextStatus, nextLabel]) => {
    status.value = nextStatus;
    label.value = nextLabel;
  },
);

const tone = computed(() => statusTone(status.value));
const text = computed(() => (status.value ? label.value || STATUS_LABELS[status.value] || status.value : ''));

const pill =
  'inline-flex h-7 shrink-0 items-center gap-1.5 rounded-full border px-2.5 text-xs font-medium whitespace-nowrap';

async function choose(next: string): Promise<void> {
  if (saving.value || next === status.value) return;
  const previous = { status: status.value, label: label.value };
  const option = props.workflow.options.find((item) => item.key === next);
  status.value = next;
  label.value = option?.label ?? 'No status';
  saving.value = true;
  try {
    const result = await apiJson<{ status: string; label: string }>(`/ajax/ui/pages/${props.pageId}/status`, {
      method: 'POST',
      body: { status: next },
    });
    status.value = result.status ?? next;
    label.value = result.label ?? label.value;
    emit('change', status.value, label.value);
    toast.success(status.value ? `Marked as ${label.value.toLowerCase()}` : 'Status cleared');
  } catch (error) {
    status.value = previous.status;
    label.value = previous.label;
    toast.error(error instanceof Error ? error.message : 'The status could not be changed.');
  } finally {
    saving.value = false;
  }
}
</script>

<template>
  <DropdownMenu v-if="props.workflow.can_edit">
    <DropdownMenuTrigger as-child>
      <button
        type="button"
        :class="
          cn(
            pill,
            'outline-none transition-colors focus-visible:ring-[3px] focus-visible:ring-ring/40 disabled:opacity-60',
            tone
              ? [tone.soft, 'hover:brightness-[0.97] dark:hover:brightness-110']
              : 'border-dashed border-border-strong text-muted-foreground hover:bg-accent hover:text-foreground',
          )
        "
        :disabled="saving"
        :aria-label="text ? `Status: ${text}. Change status` : 'Set a status'"
      >
        <span v-if="tone" :class="cn('size-1.5 rounded-full', tone.dot)" aria-hidden="true" />
        <CircleDashed v-else class="size-3.5" aria-hidden="true" />
        {{ text || 'Set status' }}
        <ChevronDown class="-mr-0.5 size-3 opacity-60" aria-hidden="true" />
      </button>
    </DropdownMenuTrigger>
    <DropdownMenuContent align="end" class="min-w-44">
      <DropdownMenuLabel>Status</DropdownMenuLabel>
      <DropdownMenuItem v-for="option in props.workflow.options" :key="option.key" @select="choose(option.key)">
        <span
          :class="cn('mx-1 size-2 shrink-0 rounded-full', statusTone(option.key)?.dot ?? 'bg-muted-foreground')"
          aria-hidden="true"
        />
        <span class="flex-1">{{ option.label }}</span>
        <Check v-if="option.key === status" class="text-foreground!" aria-hidden="true" />
      </DropdownMenuItem>
      <template v-if="status">
        <DropdownMenuSeparator />
        <DropdownMenuItem @select="choose('')">
          <CircleDashed aria-hidden="true" />
          Clear status
        </DropdownMenuItem>
      </template>
    </DropdownMenuContent>
  </DropdownMenu>
  <span v-else-if="tone && text" :class="cn(pill, tone.soft)">
    <span :class="cn('size-1.5 rounded-full', tone.dot)" aria-hidden="true" />
    {{ text }}
  </span>
</template>
