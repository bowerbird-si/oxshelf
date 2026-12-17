<script setup lang="ts">
import { computed, ref } from 'vue';
import { Link, router } from '@inertiajs/vue3';
import {
  BookOpen,
  Download,
  FolderInput,
  FolderOpen,
  LayoutGrid,
  List,
  MoreHorizontal,
  Pencil,
  Plus,
  Search,
  Shield,
  Trash2,
  X,
} from 'lucide-vue-next';
import AppLayout from '@/layouts/AppLayout.vue';
import {
  AlertDialog,
  Avatar,
  Badge,
  Button,
  Card,
  CardContent,
  Checkbox,
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
  EmptyState,
  Input,
  Select,
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
  Tabs,
  TabsList,
  TabsTrigger,
} from '@/components/ui';
import { useToast } from '@/composables/useToast';
import { refreshNavBooks } from '@/components/shell/navTree';
import { apiJson, softHueClass } from '@/lib/utils';

interface LibraryBook {
  id: number;
  name: string;
  slug: string;
  monogram: string;
  description: string;
  url: string;
  edit_url: string;
  permissions_url: string;
  export_pdf_url: string;
  delete_url: string;
  cover_url: string;
  shelf_id: number;
  shelf_name: string;
  hue: number;
  tags: string[];
  page_count: number;
  statuses: string[];
  workflow: { verified: number; in_review: number; outdated: number; draft: number };
  owner_id: number;
  owner_name: string;
  owner_initials: string;
  owner_hue: number;
  owner_avatar: string;
  updated_ts: number;
  created_ts: number;
  updated_relative: string;
  can_update: boolean;
  can_delete: boolean;
  can_permissions: boolean;
  can_export: boolean;
}

interface LibraryShelf {
  id: number;
  name: string;
  slug: string;
  monogram: string;
  description: string;
  url: string;
  edit_url: string;
  delete_url: string;
  cover_url: string;
  hue: number;
  book_count: number;
  page_count: number;
  owner_id: number;
  owner_name: string;
  owner_initials: string;
  owner_hue: number;
  owner_avatar: string;
  updated_relative: string;
  can_update: boolean;
  can_delete: boolean;
}

const props = defineProps<{
  pageTitle?: string;
  screen: {
    initialTab: string;
    initialView: string;
    isHome: boolean;
    totalPages: number;
    books: LibraryBook[];
    shelves: LibraryShelf[];
    writableShelves: Array<{ id: number; name: string }>;
    tagFacets: Array<{ label: string; count: number }>;
    ownerFacets: Array<{ id: number; name: string; count: number }>;
    statusFacets: Array<{ key: string; label: string }>;
    canCreateBook: boolean;
    canCreateShelf: boolean;
    createBookUrl: string;
    createShelfUrl: string;
  };
}>();

const toast = useToast();

const initialParams =
  typeof window !== 'undefined' ? new URLSearchParams(window.location.search) : new URLSearchParams();
const urlTab = initialParams.get('tab');
const urlView = initialParams.get('view');
const urlStatus = initialParams.get('status') ?? '';
const urlTag = initialParams.get('tag') ?? '';
const urlOwner = initialParams.get('owner') ?? '';
const urlQuery = initialParams.get('q') ?? '';
const urlSort = initialParams.get('sort') ?? '';

const activeTab = ref<string>(
  urlTab === 'shelves' || urlTab === 'books'
    ? urlTab
    : props.screen.initialTab === 'shelves'
      ? 'shelves'
      : 'books',
);
const viewMode = ref<'table' | 'grid'>(
  urlView === 'grid' || urlView === 'table'
    ? urlView
    : props.screen.initialView === 'grid'
      ? 'grid'
      : 'table',
);
const query = ref(urlQuery);
const selectedTag = ref<string>(
  props.screen.tagFacets.some((t) => t.label === urlTag) ? urlTag : '__all__',
);
const selectedOwner = ref<string>(
  props.screen.ownerFacets.some((o) => String(o.id) === urlOwner) ? urlOwner : '__all__',
);
const selectedStatus = ref<string>(
  props.screen.statusFacets.some((s) => s.key === urlStatus) ? urlStatus : '__all__',
);
const sortBy = ref<string>(
  ['updated', 'name', 'pages', 'created'].includes(urlSort) ? urlSort : 'updated',
);
const selectedBookIds = ref<number[]>([]);
const bulkMoveShelf = ref<string | null>(null);
const bulkDeleteOpen = ref(false);
const bulkBusy = ref(false);

const hasFilters = computed(
  () =>
    query.value.trim().length > 0 ||
    selectedTag.value !== '__all__' ||
    selectedOwner.value !== '__all__' ||
    selectedStatus.value !== '__all__',
);

function clearFilters(): void {
  query.value = '';
  selectedTag.value = '__all__';
  selectedOwner.value = '__all__';
  selectedStatus.value = '__all__';
}

const filteredBooks = computed(() => {
  const q = query.value.trim().toLowerCase();
  const list = props.screen.books.filter((book) => {
    if (q) {
      const hay = `${book.name} ${book.description} ${book.shelf_name} ${book.tags.join(' ')}`.toLowerCase();
      if (!hay.includes(q)) return false;
    }
    if (selectedTag.value !== '__all__' && !book.tags.includes(selectedTag.value)) return false;
    if (selectedOwner.value !== '__all__' && String(book.owner_id) !== selectedOwner.value) return false;
    if (selectedStatus.value !== '__all__' && !book.statuses.includes(selectedStatus.value)) return false;
    return true;
  });

  return [...list].sort((a, b) => {
    switch (sortBy.value) {
      case 'name':
        return a.name.localeCompare(b.name);
      case 'pages':
        return b.page_count - a.page_count || a.name.localeCompare(b.name);
      case 'created':
        return b.created_ts - a.created_ts;
      default:
        return b.updated_ts - a.updated_ts;
    }
  });
});

const filteredShelves = computed(() => {
  const q = query.value.trim().toLowerCase();
  if (!q) return props.screen.shelves;
  return props.screen.shelves.filter((shelf) =>
    `${shelf.name} ${shelf.description}`.toLowerCase().includes(q),
  );
});

const allSelected = computed(
  () =>
    filteredBooks.value.length > 0 &&
    filteredBooks.value.every((book) => selectedBookIds.value.includes(book.id)),
);

function toggleAll(val: boolean | 'indeterminate'): void {
  if (val === true) {
    selectedBookIds.value = filteredBooks.value.map((b) => b.id);
  } else {
    selectedBookIds.value = [];
  }
}

function toggleBookSelection(id: number, checked: boolean | 'indeterminate'): void {
  if (checked === true) {
    if (!selectedBookIds.value.includes(id)) selectedBookIds.value = [...selectedBookIds.value, id];
  } else {
    selectedBookIds.value = selectedBookIds.value.filter((x) => x !== id);
  }
}

async function runBulkMove(): Promise<void> {
  if (!bulkMoveShelf.value || selectedBookIds.value.length === 0) return;
  bulkBusy.value = true;
  try {
    const res = await apiJson<{ moved: number; skipped: number; shelf_name: string }>(
      '/ajax/ui/library/bulk-move',
      {
        method: 'POST',
        body: { shelf_id: Number(bulkMoveShelf.value), book_ids: selectedBookIds.value },
      },
    );
    toast.success(`Added ${res.moved} book${res.moved === 1 ? '' : 's'} to ${res.shelf_name}`);
    selectedBookIds.value = [];
    bulkMoveShelf.value = null;
    refreshNavBooks();
    router.reload({ only: ['screen', 'nav'] });
  } catch (err) {
    toast.error(err instanceof Error ? err.message : 'Could not move books.');
  } finally {
    bulkBusy.value = false;
  }
}

async function runBulkDelete(): Promise<void> {
  if (selectedBookIds.value.length === 0) return;
  bulkBusy.value = true;
  try {
    const res = await apiJson<{ deleted: number; skipped: number }>('/ajax/ui/library/bulk-delete', {
      method: 'POST',
      body: { book_ids: selectedBookIds.value },
    });
    toast.success(`Moved ${res.deleted} book${res.deleted === 1 ? '' : 's'} to recycle bin`);
    selectedBookIds.value = [];
    bulkDeleteOpen.value = false;
    refreshNavBooks();
    router.reload({ only: ['screen', 'nav'] });
  } catch (err) {
    toast.error(err instanceof Error ? err.message : 'Could not delete books.');
  } finally {
    bulkBusy.value = false;
  }
}

const tagOptions = computed(() => [
  { value: '__all__', label: 'All tags' },
  ...props.screen.tagFacets.map((t) => ({ value: t.label, label: `${t.label} (${t.count})` })),
]);

const ownerOptions = computed(() => [
  { value: '__all__', label: 'All owners' },
  ...props.screen.ownerFacets.map((o) => ({ value: String(o.id), label: `${o.name} (${o.count})` })),
]);

const statusOptions = computed(() => [
  { value: '__all__', label: 'Any status' },
  ...props.screen.statusFacets.map((s) => ({ value: s.key, label: s.label })),
]);

const sortOptions = [
  { value: 'updated', label: 'Recently updated' },
  { value: 'name', label: 'Name (A–Z)' },
  { value: 'pages', label: 'Most pages' },
  { value: 'created', label: 'Newest first' },
];

const writableShelfOptions = computed(() =>
  props.screen.writableShelves.map((s) => ({ value: String(s.id), label: s.name })),
);
</script>

<template>
  <AppLayout
    :title="props.pageTitle || (activeTab === 'shelves' ? 'Shelves' : 'Library')"
    :active-nav="props.screen.isHome ? 'home' : 'library'"
  >
    <template #actions>
      <Button
        v-if="activeTab === 'shelves' && props.screen.canCreateShelf"
        size="sm"
        as-child
      >
        <Link :href="props.screen.createShelfUrl">
          <Plus class="size-3.5" aria-hidden="true" />
          New shelf
        </Link>
      </Button>
      <Button
        v-else-if="props.screen.canCreateBook"
        size="sm"
        as-child
      >
        <Link :href="props.screen.createBookUrl">
          <Plus class="size-3.5" aria-hidden="true" />
          New book
        </Link>
      </Button>
    </template>

    <div class="flex flex-col gap-6">
      <!-- Header & metrics -->
      <div class="flex flex-col gap-4 sm:flex-row sm:items-end sm:justify-between">
        <div class="flex flex-col gap-1">
          <h1 class="text-2xl font-semibold tracking-[-0.025em] text-foreground">Library</h1>
          <p class="text-sm text-muted-foreground">
            {{ props.screen.books.length }} {{ props.screen.books.length === 1 ? 'book' : 'books' }}
            · {{ props.screen.shelves.length }} {{ props.screen.shelves.length === 1 ? 'shelf' : 'shelves' }}
            · {{ props.screen.totalPages }} {{ props.screen.totalPages === 1 ? 'page' : 'pages' }}
          </p>
        </div>

        <div class="flex items-center gap-2">
          <Tabs v-model="activeTab" class="gap-0">
            <TabsList>
              <TabsTrigger value="books">
                <BookOpen class="size-3.5" aria-hidden="true" />
                Books
                <Badge variant="secondary" size="sm" class="ml-1">{{ props.screen.books.length }}</Badge>
              </TabsTrigger>
              <TabsTrigger value="shelves">
                <FolderOpen class="size-3.5" aria-hidden="true" />
                Shelves
                <Badge variant="secondary" size="sm" class="ml-1">{{ props.screen.shelves.length }}</Badge>
              </TabsTrigger>
            </TabsList>
          </Tabs>

          <div class="inline-flex items-center rounded-md border bg-card p-0.5 shadow-xs">
            <Button
              :variant="viewMode === 'table' ? 'secondary' : 'ghost'"
              size="icon-xs"
              aria-label="Table view"
              :aria-pressed="viewMode === 'table'"
              @click="viewMode = 'table'"
            >
              <List class="size-3.5" aria-hidden="true" />
            </Button>
            <Button
              :variant="viewMode === 'grid' ? 'secondary' : 'ghost'"
              size="icon-xs"
              aria-label="Grid view"
              :aria-pressed="viewMode === 'grid'"
              @click="viewMode = 'grid'"
            >
              <LayoutGrid class="size-3.5" aria-hidden="true" />
            </Button>
          </div>
        </div>
      </div>

      <!-- Filter toolbar -->
      <div class="flex flex-wrap items-center gap-2.5">
        <div class="relative min-w-[14rem] flex-1 sm:max-w-xs">
          <Search
            class="pointer-events-none absolute top-1/2 left-2.5 size-4 -translate-y-1/2 text-muted-foreground"
            aria-hidden="true"
          />
          <Input
            v-model="query"
            type="search"
            :placeholder="activeTab === 'books' ? 'Filter books…' : 'Filter shelves…'"
            class="h-8 pl-8 text-[0.8125rem]"
          />
        </div>

        <template v-if="activeTab === 'books'">
          <Select
            v-if="props.screen.tagFacets.length > 0"
            v-model="selectedTag"
            :options="tagOptions"
            size="sm"
            class="w-36"
          />
          <Select
            v-if="props.screen.ownerFacets.length > 1"
            v-model="selectedOwner"
            :options="ownerOptions"
            size="sm"
            class="w-36"
          />
          <Select
            v-model="selectedStatus"
            :options="statusOptions"
            size="sm"
            class="w-34"
          />
          <Select
            v-model="sortBy"
            :options="sortOptions"
            size="sm"
            class="w-40"
          />
        </template>

        <Button v-if="hasFilters" variant="ghost" size="sm" @click="clearFilters">
          <X class="size-3.5" aria-hidden="true" />
          Reset
        </Button>
      </div>

      <!-- Bulk actions bar -->
      <div
        v-if="activeTab === 'books' && selectedBookIds.length > 0"
        class="flex flex-wrap items-center justify-between gap-3 rounded-lg border border-primary/25 bg-primary/5 px-3.5 py-2.5"
      >
        <div class="flex items-center gap-2 text-sm font-medium text-foreground">
          <Badge variant="default" size="sm">{{ selectedBookIds.length }}</Badge>
          <span>selected</span>
          <Button variant="ghost" size="xs" @click="selectedBookIds = []">Clear</Button>
        </div>

        <div class="flex flex-wrap items-center gap-2">
          <template v-if="writableShelfOptions.length > 0">
            <Select
              v-model="bulkMoveShelf"
              :options="writableShelfOptions"
              placeholder="Add to shelf…"
              size="sm"
              class="w-44"
            />
            <Button
              variant="outline"
              size="sm"
              :disabled="!bulkMoveShelf || bulkBusy"
              :loading="bulkBusy"
              @click="runBulkMove"
            >
              <FolderInput class="size-3.5" aria-hidden="true" />
              Add to shelf
            </Button>
          </template>
          <Button
            variant="destructive"
            size="sm"
            :disabled="bulkBusy"
            @click="bulkDeleteOpen = true"
          >
            <Trash2 class="size-3.5" aria-hidden="true" />
            Delete
          </Button>
        </div>
      </div>

      <!-- BOOKS TAB -->
      <template v-if="activeTab === 'books'">
        <EmptyState
          v-if="filteredBooks.length === 0"
          :icon="BookOpen"
          :title="hasFilters ? 'No matching books' : 'No books yet'"
          :description="
            hasFilters
              ? 'Try clearing or loosening your filters.'
              : 'Create your first book to start organizing pages and chapters.'
          "
        >
          <Button v-if="hasFilters" variant="outline" size="sm" @click="clearFilters">
            Clear filters
          </Button>
          <Button v-else-if="props.screen.canCreateBook" size="sm" as-child>
            <Link :href="props.screen.createBookUrl">
              <Plus class="size-3.5" aria-hidden="true" />
              New book
            </Link>
          </Button>
        </EmptyState>

        <!-- Books Table -->
        <Card v-else-if="viewMode === 'table'" class="overflow-hidden">
          <Table>
            <TableHeader>
              <TableRow>
                <TableHead class="w-10">
                  <Checkbox
                    :model-value="allSelected ? true : selectedBookIds.length > 0 ? 'indeterminate' : false"
                    aria-label="Select all books"
                    @update:model-value="toggleAll"
                  />
                </TableHead>
                <TableHead>Book</TableHead>
                <TableHead class="hidden md:table-cell">Shelf</TableHead>
                <TableHead class="hidden sm:table-cell text-right">Pages</TableHead>
                <TableHead class="hidden lg:table-cell">Owner</TableHead>
                <TableHead class="text-right">Updated</TableHead>
                <TableHead class="w-10" />
              </TableRow>
            </TableHeader>
            <TableBody>
              <TableRow v-for="book in filteredBooks" :key="book.id" class="group">
                <TableCell>
                  <Checkbox
                    :model-value="selectedBookIds.includes(book.id)"
                    :aria-label="`Select ${book.name}`"
                    @update:model-value="(val) => toggleBookSelection(book.id, val)"
                  />
                </TableCell>
                <TableCell>
                  <Link :href="book.url" class="flex items-center gap-3">
                    <div
                      v-if="book.cover_url"
                      class="size-9 shrink-0 overflow-hidden rounded-md border bg-muted"
                    >
                      <img :src="book.cover_url" :alt="book.name" class="size-full object-cover" />
                    </div>
                    <div
                      v-else
                      :class="[
                        'flex size-9 shrink-0 items-center justify-center rounded-md text-xs font-semibold',
                        softHueClass(book.hue),
                      ]"
                    >
                      {{ book.monogram }}
                    </div>
                    <div class="min-w-0">
                      <div class="truncate font-medium text-foreground group-hover:text-primary">
                        {{ book.name }}
                      </div>
                      <div
                        v-if="book.description"
                        class="truncate text-xs text-muted-foreground max-w-md"
                      >
                        {{ book.description }}
                      </div>
                      <div v-if="book.tags.length" class="mt-1 flex flex-wrap gap-1">
                        <Badge
                          v-for="tag in book.tags.slice(0, 3)"
                          :key="tag"
                          variant="outline"
                          size="sm"
                        >
                          {{ tag }}
                        </Badge>
                      </div>
                    </div>
                  </Link>
                </TableCell>
                <TableCell class="hidden md:table-cell">
                  <Badge variant="secondary" size="sm">{{ book.shelf_name }}</Badge>
                </TableCell>
                <TableCell class="hidden sm:table-cell text-right tabular-nums text-muted-foreground">
                  {{ book.page_count }}
                </TableCell>
                <TableCell class="hidden lg:table-cell">
                  <div class="flex items-center gap-2">
                    <Avatar
                      :src="book.owner_avatar || null"
                      :name="book.owner_name"
                      :initials="book.owner_initials"
                      :hue="book.owner_hue"
                      size="xs"
                    />
                    <span class="truncate text-xs text-muted-foreground">{{ book.owner_name }}</span>
                  </div>
                </TableCell>
                <TableCell class="text-right text-xs text-muted-foreground whitespace-nowrap">
                  {{ book.updated_relative }}
                </TableCell>
                <TableCell>
                  <DropdownMenu>
                    <DropdownMenuTrigger as-child>
                      <Button variant="ghost" size="icon-xs" aria-label="Book actions">
                        <MoreHorizontal class="size-4" aria-hidden="true" />
                      </Button>
                    </DropdownMenuTrigger>
                    <DropdownMenuContent align="end">
                      <DropdownMenuItem v-if="book.can_update" as-child>
                        <Link :href="book.edit_url">
                          <Pencil class="size-3.5" aria-hidden="true" />
                          Edit book
                        </Link>
                      </DropdownMenuItem>
                      <DropdownMenuItem v-if="book.can_permissions" as-child>
                        <Link :href="book.permissions_url">
                          <Shield class="size-3.5" aria-hidden="true" />
                          Permissions
                        </Link>
                      </DropdownMenuItem>
                      <DropdownMenuItem v-if="book.can_export" as-child>
                        <a :href="book.export_pdf_url">
                          <Download class="size-3.5" aria-hidden="true" />
                          Export PDF
                        </a>
                      </DropdownMenuItem>
                      <template v-if="book.can_delete">
                        <DropdownMenuSeparator />
                        <DropdownMenuItem class="text-destructive focus:text-destructive" as-child>
                          <Link :href="book.delete_url">
                            <Trash2 class="size-3.5" aria-hidden="true" />
                            Delete
                          </Link>
                        </DropdownMenuItem>
                      </template>
                    </DropdownMenuContent>
                  </DropdownMenu>
                </TableCell>
              </TableRow>
            </TableBody>
          </Table>
        </Card>

        <!-- Books Grid -->
        <div v-else class="grid grid-cols-1 gap-4 sm:grid-cols-2 lg:grid-cols-3">
          <Card
            v-for="book in filteredBooks"
            :key="book.id"
            class="group overflow-hidden transition-colors hover:border-border-strong"
          >
            <Link :href="book.url" class="block">
              <div class="relative aspect-[16/9] w-full overflow-hidden border-b bg-muted/50">
                <img
                  v-if="book.cover_url"
                  :src="book.cover_url"
                  :alt="book.name"
                  class="size-full object-cover transition-transform duration-300 group-hover:scale-[1.02]"
                />
                <div
                  v-else
                  :class="[
                    'flex size-full items-center justify-center text-3xl font-bold tracking-tight',
                    softHueClass(book.hue),
                  ]"
                >
                  {{ book.monogram }}
                </div>
                <Badge variant="secondary" size="sm" class="absolute top-2.5 left-2.5 bg-background/90 backdrop-blur-xs">
                  {{ book.shelf_name }}
                </Badge>
              </div>
              <CardContent class="flex flex-col gap-2 p-4">
                <div class="flex items-start justify-between gap-2">
                  <h2 class="line-clamp-1 text-base font-semibold text-foreground group-hover:text-primary">
                    {{ book.name }}
                  </h2>
                  <span class="shrink-0 text-xs text-muted-foreground tabular-nums">
                    {{ book.page_count }}p
                  </span>
                </div>
                <p v-if="book.description" class="line-clamp-2 text-xs leading-relaxed text-muted-foreground">
                  {{ book.description }}
                </p>
                <div class="mt-auto flex items-center justify-between pt-2 text-xs text-muted-foreground">
                  <div class="flex items-center gap-1.5 min-w-0">
                    <Avatar
                      :src="book.owner_avatar || null"
                      :name="book.owner_name"
                      :initials="book.owner_initials"
                      :hue="book.owner_hue"
                      size="xs"
                    />
                    <span class="truncate">{{ book.owner_name }}</span>
                  </div>
                  <span class="shrink-0">{{ book.updated_relative }}</span>
                </div>
              </CardContent>
            </Link>
          </Card>
        </div>
      </template>

      <!-- SHELVES TAB -->
      <template v-else>
        <EmptyState
          v-if="filteredShelves.length === 0"
          :icon="FolderOpen"
          :title="hasFilters ? 'No matching shelves' : 'No shelves yet'"
          :description="
            hasFilters
              ? 'Try another search query.'
              : 'Group related books into shelves for easier discovery.'
          "
        >
          <Button v-if="props.screen.canCreateShelf" size="sm" as-child>
            <Link :href="props.screen.createShelfUrl">
              <Plus class="size-3.5" aria-hidden="true" />
              New shelf
            </Link>
          </Button>
        </EmptyState>

        <Card v-else-if="viewMode === 'table'" class="overflow-hidden">
          <Table>
            <TableHeader>
              <TableRow>
                <TableHead>Shelf</TableHead>
                <TableHead class="text-right">Books</TableHead>
                <TableHead class="hidden sm:table-cell text-right">Pages</TableHead>
                <TableHead class="hidden lg:table-cell">Owner</TableHead>
                <TableHead class="text-right">Updated</TableHead>
              </TableRow>
            </TableHeader>
            <TableBody>
              <TableRow v-for="shelf in filteredShelves" :key="shelf.id" class="group">
                <TableCell>
                  <Link :href="shelf.url" class="flex items-center gap-3">
                    <div
                      :class="[
                        'flex size-9 shrink-0 items-center justify-center rounded-md text-xs font-semibold',
                        softHueClass(shelf.hue),
                      ]"
                    >
                      {{ shelf.monogram }}
                    </div>
                    <div class="min-w-0">
                      <div class="truncate font-medium text-foreground group-hover:text-primary">
                        {{ shelf.name }}
                      </div>
                      <div v-if="shelf.description" class="truncate text-xs text-muted-foreground max-w-md">
                        {{ shelf.description }}
                      </div>
                    </div>
                  </Link>
                </TableCell>
                <TableCell class="text-right tabular-nums text-muted-foreground">{{ shelf.book_count }}</TableCell>
                <TableCell class="hidden sm:table-cell text-right tabular-nums text-muted-foreground">
                  {{ shelf.page_count }}
                </TableCell>
                <TableCell class="hidden lg:table-cell">
                  <div class="flex items-center gap-2">
                    <Avatar
                      :src="shelf.owner_avatar || null"
                      :name="shelf.owner_name"
                      :initials="shelf.owner_initials"
                      :hue="shelf.owner_hue"
                      size="xs"
                    />
                    <span class="truncate text-xs text-muted-foreground">{{ shelf.owner_name }}</span>
                  </div>
                </TableCell>
                <TableCell class="text-right text-xs text-muted-foreground whitespace-nowrap">
                  {{ shelf.updated_relative }}
                </TableCell>
              </TableRow>
            </TableBody>
          </Table>
        </Card>

        <div v-else class="grid grid-cols-1 gap-4 sm:grid-cols-2 lg:grid-cols-3">
          <Card
            v-for="shelf in filteredShelves"
            :key="shelf.id"
            class="group overflow-hidden transition-colors hover:border-border-strong"
          >
            <Link :href="shelf.url" class="block">
              <div class="relative aspect-[16/9] w-full overflow-hidden border-b bg-muted/50">
                <img
                  v-if="shelf.cover_url"
                  :src="shelf.cover_url"
                  :alt="shelf.name"
                  class="size-full object-cover"
                />
                <div
                  v-else
                  :class="[
                    'flex size-full items-center justify-center text-3xl font-bold',
                    softHueClass(shelf.hue),
                  ]"
                >
                  {{ shelf.monogram }}
                </div>
              </div>
              <CardContent class="flex flex-col gap-1.5 p-4">
                <h2 class="line-clamp-1 text-base font-semibold text-foreground group-hover:text-primary">
                  {{ shelf.name }}
                </h2>
                <p v-if="shelf.description" class="line-clamp-2 text-xs text-muted-foreground">
                  {{ shelf.description }}
                </p>
                <div class="flex items-center justify-between pt-2 text-xs text-muted-foreground">
                  <span>{{ shelf.book_count }} books · {{ shelf.page_count }} pages</span>
                  <span>{{ shelf.updated_relative }}</span>
                </div>
              </CardContent>
            </Link>
          </Card>
        </div>
      </template>
    </div>

    <AlertDialog
      v-model:open="bulkDeleteOpen"
      title="Move selected books to recycle bin?"
      :description="`This will move ${selectedBookIds.length} book${selectedBookIds.length === 1 ? '' : 's'} to the recycle bin.`"
      confirm-label="Delete books"
      destructive
      :loading="bulkBusy"
      :close-on-confirm="false"
      @confirm="runBulkDelete"
    />
  </AppLayout>
</template>
