<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue';
import { Link } from '@inertiajs/vue3';
import { ExternalLink, FileText, RefreshCw, Search, Waypoints } from 'lucide-vue-next';
import AppLayout from '@/layouts/AppLayout.vue';
import { Badge, Button, Card, EmptyState, Input, Select } from '@/components/ui';
import { apiJson, mountUrl } from '@/lib/utils';

interface SeedPage {
  id: number;
  name: string;
  book_slug: string;
  url: string;
  graph_url: string;
}

interface ApiGraphNode {
  id: number | string;
  kind: string;
  title?: string;
  label?: string;
  url?: string;
  status?: string | null;
}

interface ApiGraphEdge {
  from_id?: number;
  from_kind?: string;
  to_id?: number;
  to_kind?: string;
  source?: string;
  target?: string;
  kind?: string;
}

interface GraphNode {
  id: string;
  entity_id?: number;
  kind: string;
  label: string;
  url?: string;
  status?: string | null;
}

interface GraphEdge {
  source: string;
  target: string;
  kind?: string;
}

interface PositionedNode extends GraphNode {
  x: number;
  y: number;
  isCenter: boolean;
}

const props = defineProps<{
  pageTitle?: string;
  pages: SeedPage[];
}>();

const search = ref('');
const hops = ref<string>('2');
const selectedPageId = ref<number | null>(props.pages[0]?.id ?? null);
const loading = ref(false);
const error = ref<string | null>(null);
const rawNodes = ref<GraphNode[]>([]);
const rawEdges = ref<GraphEdge[]>([]);
const hoveredNode = ref<PositionedNode | null>(null);

const filteredPages = computed(() => {
  const q = search.value.trim().toLowerCase();
  if (!q) return props.pages;
  return props.pages.filter((p) => `${p.name} ${p.book_slug}`.toLowerCase().includes(q));
});

const centerNodeId = computed(() => (selectedPageId.value ? `page:${selectedPageId.value}` : ''));

const positionedNodes = computed<PositionedNode[]>(() => {
  const list = rawNodes.value;
  if (!list.length) return [];
  const cx = 420;
  const cy = 260;
  const centerIdx = list.findIndex((n) => n.id === centerNodeId.value);
  const center = centerIdx >= 0 ? list[centerIdx] : list[0];
  const others = list.filter((n) => n.id !== center.id);
  const out: PositionedNode[] = [{ ...center, x: cx, y: cy, isCenter: true }];

  const ring1 = others.slice(0, Math.min(others.length, 10));
  const ring2 = others.slice(10);

  ring1.forEach((node, idx) => {
    const angle = (idx / Math.max(ring1.length, 1)) * Math.PI * 2 - Math.PI / 2;
    out.push({
      ...node,
      x: cx + Math.cos(angle) * 145,
      y: cy + Math.sin(angle) * 125,
      isCenter: false,
    });
  });

  ring2.forEach((node, idx) => {
    const angle = (idx / Math.max(ring2.length, 1)) * Math.PI * 2 - Math.PI / 4;
    out.push({
      ...node,
      x: cx + Math.cos(angle) * 265,
      y: cy + Math.sin(angle) * 205,
      isCenter: false,
    });
  });

  return out;
});

const nodeById = computed(() => new Map(positionedNodes.value.map((n) => [n.id, n])));

const positionedEdges = computed(() =>
  rawEdges.value
    .map((e) => {
      const from = nodeById.value.get(e.source);
      const to = nodeById.value.get(e.target);
      if (!from || !to) return null;
      return { from, to, key: `${e.source}->${e.target}` };
    })
    .filter((x): x is { from: PositionedNode; to: PositionedNode; key: string } => x !== null),
);

async function loadGraph(): Promise<void> {
  if (!selectedPageId.value) return;
  loading.value = true;
  error.value = null;
  try {
    const data = await apiJson<{ nodes?: ApiGraphNode[]; edges?: ApiGraphEdge[] }>(
      `/ajax/graph/page/${selectedPageId.value}?hops=${hops.value}`,
    );
    rawNodes.value = (data.nodes ?? []).map((n) => {
      const entityId = typeof n.id === 'number' ? n.id : Number(String(n.id).split(':').pop()) || undefined;
      const key = typeof n.id === 'string' && n.id.includes(':') ? n.id : `${n.kind}:${n.id}`;
      return {
        id: key,
        entity_id: entityId,
        kind: n.kind,
        label: n.title || n.label || key,
        url: n.url,
        status: n.status ?? null,
      };
    });
    rawEdges.value = (data.edges ?? []).map((e) => ({
      source: e.source ?? `${e.from_kind ?? 'page'}:${e.from_id ?? ''}`,
      target: e.target ?? `${e.to_kind ?? 'page'}:${e.to_id ?? ''}`,
      kind: e.kind,
    }));
  } catch (err) {
    error.value = err instanceof Error ? err.message : 'Unable to load graph neighborhood.';
    rawNodes.value = [];
    rawEdges.value = [];
  } finally {
    loading.value = false;
  }
}

watch([selectedPageId, hops], loadGraph);
onMounted(loadGraph);

const plural = (count: number, one: string, many: string) => `${count} ${count === 1 ? one : many}`;
/** A page nothing links to or from: say so instead of showing a lone dot. */
const isolated = computed(() => !loading.value && !error.value && positionedNodes.value.length <= 1);

function focusNode(node: PositionedNode): void {
  if (node.kind === 'page' && node.entity_id) selectedPageId.value = node.entity_id;
}

const hopOptions = [
  { value: '1', label: '1 hop' },
  { value: '2', label: '2 hops' },
];
</script>

<template>
  <AppLayout :title="props.pageTitle || 'Knowledge Graph'" active-nav="graph">
    <template #actions>
      <Select v-model="hops" :options="hopOptions" size="sm" class="w-28" />
      <Button variant="outline" size="sm" :disabled="loading" @click="loadGraph">
        <RefreshCw class="size-3.5" :class="loading ? 'animate-spin' : ''" aria-hidden="true" />
        Refresh
      </Button>
    </template>

    <div class="flex flex-col gap-6">
      <div class="flex flex-col gap-1">
        <div class="flex items-center gap-2">
          <Waypoints class="size-5 text-primary" aria-hidden="true" />
          <h1 class="text-2xl font-semibold tracking-[-0.025em]">Knowledge Graph</h1>
        </div>
        <p class="text-sm text-muted-foreground">
          Explore wikilinks, backlinks, and hierarchical relationships across visible pages.
        </p>
      </div>

      <EmptyState
        v-if="props.pages.length === 0"
        :icon="Waypoints"
        title="No published pages to map"
        description="Publish pages and connect them with [[wikilinks]] to visualize your knowledge graph."
      />

      <div v-else class="grid grid-cols-1 gap-6 lg:grid-cols-[17rem_minmax(0,1fr)]">
        <!-- Page selector rail -->
        <Card class="flex max-h-[34rem] flex-col overflow-hidden">
          <div class="border-b p-3">
            <div class="relative">
              <Search
                class="pointer-events-none absolute top-1/2 left-2.5 size-3.5 -translate-y-1/2 text-muted-foreground"
                aria-hidden="true"
              />
              <Input v-model="search" placeholder="Focus page…" aria-label="Find a page to focus" class="h-8 pl-8 text-xs" />
            </div>
          </div>
          <div class="flex-1 divide-y divide-border/50 overflow-y-auto">
            <button
              v-for="p in filteredPages"
              :key="p.id"
              type="button"
              class="flex w-full items-center gap-2.5 px-3.5 py-2.5 text-left text-xs outline-none transition-colors hover:bg-muted/50 focus-visible:bg-muted/50 focus-visible:ring-[3px] focus-visible:ring-ring/40 focus-visible:ring-inset"
              :class="selectedPageId === p.id ? 'bg-primary/10 font-medium text-primary hover:bg-primary/10' : 'text-foreground'"
              :aria-current="selectedPageId === p.id ? 'true' : undefined"
              @click="selectedPageId = p.id"
            >
              <FileText class="size-3.5 shrink-0 opacity-70" aria-hidden="true" />
              <span class="truncate">{{ p.name }}</span>
            </button>
            <p v-if="filteredPages.length === 0" class="px-3.5 py-6 text-center text-xs text-muted-foreground">
              No pages match “{{ search.trim() }}”.
            </p>
          </div>
        </Card>

        <!-- SVG Graph Canvas -->
        <Card class="relative flex min-h-[34rem] flex-col overflow-hidden">
          <div class="flex items-center justify-between border-b px-4 py-2.5 text-xs text-muted-foreground">
            <span class="tabular-nums" aria-live="polite">
              <template v-if="loading">Loading…</template>
              <template v-else>
                {{ plural(positionedNodes.length, 'node', 'nodes') }} ·
                {{ plural(positionedEdges.length, 'link', 'links') }}
              </template>
            </span>
            <Link
              v-if="hoveredNode?.url"
              :href="mountUrl(hoveredNode.url)"
              class="inline-flex items-center gap-1 font-medium text-primary hover:underline"
            >
              Open "{{ hoveredNode.label }}"
              <ExternalLink class="size-3" aria-hidden="true" />
            </Link>
          </div>

          <div v-if="error" class="flex flex-1 items-center justify-center p-8 text-sm text-destructive">
            {{ error }}
          </div>

          <div v-else class="relative flex-1 bg-grid">
            <svg
              viewBox="0 0 840 520"
              class="size-full min-h-[30rem] transition-opacity duration-200"
              :class="loading && 'opacity-50'"
              role="group"
              aria-label="Link graph"
            >
              <g>
                <line
                  v-for="edge in positionedEdges"
                  :key="edge.key"
                  :x1="edge.from.x"
                  :y1="edge.from.y"
                  :x2="edge.to.x"
                  :y2="edge.to.y"
                  class="stroke-border-strong"
                  stroke-width="1.25"
                  stroke-linecap="round"
                />
              </g>
              <g>
                <g
                  v-for="node in positionedNodes"
                  :key="node.id"
                  class="group/node cursor-pointer outline-none"
                  role="button"
                  tabindex="0"
                  :aria-label="node.isCenter ? `${node.label}, focused page` : `Focus ${node.label}`"
                  @mouseenter="hoveredNode = node"
                  @focus="hoveredNode = node"
                  @click="focusNode(node)"
                  @keydown.enter.prevent="focusNode(node)"
                  @keydown.space.prevent="focusNode(node)"
                >
                  <!-- Halo: always on for the focus page, on hover or focus elsewhere. -->
                  <circle
                    :cx="node.x"
                    :cy="node.y"
                    :r="node.isCenter ? 22 : 15"
                    :class="
                      node.isCenter
                        ? 'fill-primary/12'
                        : 'fill-primary/0 transition-[fill] group-hover/node:fill-primary/12 group-focus-visible/node:fill-primary/20'
                    "
                  />
                  <circle
                    :cx="node.x"
                    :cy="node.y"
                    :r="node.isCenter ? 13 : 8"
                    :class="
                      node.isCenter
                        ? 'fill-primary stroke-background'
                        : 'fill-card stroke-primary/75 transition-[fill] group-hover/node:fill-primary/25'
                    "
                    stroke-width="2"
                  />
                  <!-- The label carries a background-coloured outline so edges never cut through it. -->
                  <text
                    :x="node.x"
                    :y="node.y + (node.isCenter ? 34 : 25)"
                    text-anchor="middle"
                    class="fill-foreground stroke-background text-[11px] select-none [paint-order:stroke] [stroke-linejoin:round] [stroke-width:4px]"
                    :class="node.isCenter ? 'font-semibold' : 'font-medium'"
                  >
                    {{ node.label.length > 26 ? `${node.label.slice(0, 24)}…` : node.label }}
                  </text>
                </g>
              </g>
            </svg>

            <p
              v-if="isolated"
              class="pointer-events-none absolute inset-x-6 top-[62%] text-center text-xs leading-relaxed text-muted-foreground"
            >
              Nothing links to or from this page yet.<br />
              Type <code class="rounded-sm border bg-card px-1 py-px font-mono text-[0.6875rem] text-foreground">[[</code>
              in the editor to connect it to another page.
            </p>

            <div
              v-if="positionedNodes.length > 1"
              class="pointer-events-none absolute bottom-4 left-4 flex items-center gap-3.5 text-[0.6875rem] text-muted-foreground"
              aria-hidden="true"
            >
              <span class="inline-flex items-center gap-1.5">
                <span class="size-2.5 rounded-full bg-primary" />
                Focus page
              </span>
              <span class="inline-flex items-center gap-1.5">
                <span class="size-2.5 rounded-full border-2 border-primary/75 bg-card" />
                Linked
              </span>
            </div>

            <div
              v-if="hoveredNode"
              class="absolute right-4 bottom-4 flex items-center gap-3 rounded-lg border bg-popover/95 px-3.5 py-2.5 text-xs shadow-overlay backdrop-blur-xs"
            >
              <Badge variant="secondary" size="sm">{{ hoveredNode.kind }}</Badge>
              <span class="font-medium text-foreground">{{ hoveredNode.label }}</span>
              <Link
                v-if="hoveredNode.url"
                :href="mountUrl(hoveredNode.url)"
                class="font-medium text-primary hover:underline"
              >
                Visit →
              </Link>
            </div>
          </div>
        </Card>
      </div>
    </div>
  </AppLayout>
</template>
