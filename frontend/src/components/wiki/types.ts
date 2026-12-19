/** Props and API shapes shared by the page reader components. */
import type { CommentNode, HeadingItem } from '@/types/inertia';

export type { CommentNode, HeadingItem };

export interface SubPage {
  id: number;
  name: string;
  url: string;
  status: string | null;
  status_label: string;
}

export interface PageTag {
  name: string;
  value: string;
  label: string;
  name_url: string;
  url: string;
}

export interface Backlink {
  id: number;
  kind: string;
  name: string;
  book_name: string;
  url: string;
}

/** Reader rows carry a name and a URL; managed rows carry everything. */
export interface ReaderAttachment {
  id?: number;
  name: string;
  url: string;
  external?: boolean;
}

export interface ManagedAttachment {
  id: number;
  name: string;
  extension: string;
  external: boolean;
  order: number;
  url: string;
  download_url: string;
  can_update: boolean;
  can_delete: boolean;
}

export interface AttachmentListResponse {
  attachments: ManagedAttachment[];
  has_more: boolean;
  can_edit: boolean;
  can_create: boolean;
}

export interface PageMenu {
  is_member: boolean;
  is_favourite: boolean;
  can_watch: boolean;
  watch_level: string;
  watch_effective: string;
  is_watching: boolean;
  can_revisions: boolean;
  revision_count: number;
  can_edit: boolean;
  can_copy: boolean;
  can_move: boolean;
  can_permissions: boolean;
  can_export: boolean;
  can_delete: boolean;
  edit_url: string;
  revisions_url: string;
  copy_url: string;
  move_url: string;
  permissions_url: string;
  export_pdf_url: string;
  export_md_url: string;
  export_html_url: string;
  export_txt_url: string;
  export_zip_url: string;
  delete_url: string;
}

export interface WorkflowOption {
  key: string;
  label: string;
}

export interface PageWorkflow {
  can_edit: boolean;
  status: string;
  label: string;
  options: WorkflowOption[];
}

export interface PageScreen {
  mirror?: { path: string; url?: string | null } | null;
  id: number;
  name: string;
  html: string;
  sub_pages: SubPage[];
  new_sub_page_url: string;
  graph_url: string;
  author_name: string;
  author_initials: string;
  author_hue: string | number;
  author_avatar: string;
  updated_relative: string;
  tags: PageTag[];
  headings: HeadingItem[];
  toc_id_prefix: string;
  backlinks: Backlink[];
  reference_count: number;
  references_url: string;
  attachments: ReaderAttachment[];
  reader_attachments: boolean;
  attachment_endpoint: string;
  attachments_next?: string;
  can_manage_media: boolean;
  comments_enabled: boolean;
  page_menu: PageMenu | null;
  workflow: PageWorkflow | null;
}

export interface CommentListResponse {
  page_id: number;
  can_create: boolean;
  total: number;
  active: CommentNode[];
  archived: CommentNode[];
}

export interface MediaImage {
  id: number;
  name: string;
  url: string;
  thumb_url: string;
  can_update: boolean;
  can_delete: boolean;
}

export interface MediaListResponse {
  images: MediaImage[];
  page: number;
  has_more: boolean;
  can_create: boolean;
}

export interface HoverPreview {
  title: string;
  breadcrumbs: { label: string }[];
  excerpt: string;
  status: string | null;
  updated_relative: string | null;
}

/** Look of a workflow status across the reader. */
export const STATUS_TONES: Record<string, { dot: string; text: string; soft: string }> = {
  verified: { dot: 'bg-success', text: 'text-success', soft: 'border-success/25 bg-success/10 text-success' },
  in_review: { dot: 'bg-info', text: 'text-info', soft: 'border-info/25 bg-info/10 text-info' },
  outdated: { dot: 'bg-warning', text: 'text-warning', soft: 'border-warning/30 bg-warning/12 text-warning' },
  draft: {
    dot: 'bg-muted-foreground',
    text: 'text-muted-foreground',
    soft: 'border-border bg-muted text-muted-foreground',
  },
};

export const STATUS_LABELS: Record<string, string> = {
  verified: 'Verified',
  in_review: 'In review',
  outdated: 'Outdated',
  draft: 'Draft',
};

export function statusTone(status: string | null | undefined) {
  return STATUS_TONES[status ?? ''] ?? null;
}

/** `ox-avatar-hue-3` (server class) or a plain number. */
export function hueIndex(value: string | number | null | undefined): number | null {
  if (typeof value === 'number') return value;
  const match = /(\d+)$/u.exec(value ?? '');
  return match ? Number(match[1]) : null;
}
