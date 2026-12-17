<script setup lang="ts">
import { computed, type Component } from 'vue';
import { Download, FileArchive, FileCode, FileText, FileType } from 'lucide-vue-next';
import {
  Button,
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuTrigger,
  Tooltip,
} from '@/components/ui';
import { mountUrl } from '@/lib/utils';

/** Download the page in another format. */
const props = defineProps<{
  pdfUrl?: string;
  markdownUrl?: string;
  htmlUrl?: string;
  textUrl?: string;
  zipUrl?: string;
}>();

interface Format {
  label: string;
  hint: string;
  icon: Component;
  url: string;
}

const formats = computed<Format[]>(() => {
  const all: { label: string; hint: string; icon: Component; url: string | undefined }[] = [
    { label: 'PDF', hint: '.pdf', icon: FileType, url: props.pdfUrl },
    { label: 'Markdown', hint: '.md', icon: FileText, url: props.markdownUrl },
    { label: 'Web page', hint: '.html', icon: FileCode, url: props.htmlUrl },
    { label: 'Plain text', hint: '.txt', icon: FileText, url: props.textUrl },
    { label: 'Portable archive', hint: '.zip', icon: FileArchive, url: props.zipUrl },
  ];
  return all.filter((format): format is Format => Boolean(format.url));
});

/** A download keeps the reader on the page, whatever the response headers say. */
function download(url: string): void {
  const link = document.createElement('a');
  link.href = mountUrl(url);
  link.download = '';
  link.rel = 'noopener';
  document.body.append(link);
  link.click();
  link.remove();
}
</script>

<template>
  <DropdownMenu v-if="formats.length">
    <Tooltip content="Export">
      <DropdownMenuTrigger as-child>
        <Button variant="ghost" size="icon-sm" aria-label="Export page">
          <Download aria-hidden="true" />
        </Button>
      </DropdownMenuTrigger>
    </Tooltip>
    <DropdownMenuContent align="end" class="min-w-48">
      <DropdownMenuLabel>Export as</DropdownMenuLabel>
      <DropdownMenuItem v-for="format in formats" :key="format.hint" @select="download(format.url)">
        <component :is="format.icon" aria-hidden="true" />
        <span class="flex-1">{{ format.label }}</span>
        <span class="font-mono text-[0.6875rem] text-muted-foreground">{{ format.hint }}</span>
      </DropdownMenuItem>
    </DropdownMenuContent>
  </DropdownMenu>
</template>
