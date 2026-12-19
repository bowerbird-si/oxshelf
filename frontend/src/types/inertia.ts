export interface AppColors {
  primary: string | null;
  primaryDark: string | null;
  shelf: string | null;
  book: string | null;
  chapter: string | null;
  page: string | null;
}

export interface FooterLink {
  label: string;
  url: string;
}

export interface AppConfig {
  name: string;
  mount: string;
  url: string;
  logo: string | null;
  nameInHeader: boolean;
  publicAccess: boolean;
  darkMode: boolean;
  locale: string;
  version: string;
  authMethod: 'standard' | 'ldap' | 'oidc' | 'saml2' | string;
  githubOnly: boolean;
  oidcName: string;
  saml2Name: string;
  registrationEnabled: boolean;
  drawioEnabled: boolean;
  embeddingsEnabled: boolean;
  mcpEnabled?: boolean;
  footerLinks: FooterLink[];
  colors: AppColors;
}

export interface AuthUser {
  id: number;
  name: string;
  slug: string;
  email: string;
  initials: string;
  hue: number;
  avatar_url: string | null;
  profile_url: string;
  can_settings: boolean;
}

export interface AuthPreferences {
  darkMode: boolean;
  booksView: string;
  shelfView: string;
  shelvesView: string;
  shortcutsEnabled: boolean;
  shortcutMap: Record<string, string>;
}

export interface AuthState {
  user: AuthUser | null;
  isGuest: boolean;
  permissions: Record<string, boolean>;
  preferences: AuthPreferences;
}

export interface FlashMessages {
  success?: string;
  error?: string;
  warning?: string;
  info?: string;
}

export interface NavShelf {
  id: number;
  name: string;
  slug: string;
  url: string;
  book_ids: number[];
  hue: number;
}

export interface NavBook {
  id: number;
  name: string;
  slug: string;
  url: string;
  hue: number;
}

export interface NavTreeNode {
  id: number;
  kind: 'chapter' | 'page';
  name: string;
  slug: string;
  url: string;
  draft?: boolean;
  children: NavTreeNode[];
}

export interface NavData {
  shelves: NavShelf[];
  books: NavBook[];
}

export interface BreadcrumbItem {
  label: string;
  url?: string;
  kind?: string;
  current?: boolean;
}

export interface HeadingItem {
  id: string;
  text: string;
  level: number;
}

export interface SharedProps {
  app: AppConfig;
  auth: AuthState;
  flash: FlashMessages;
  errors: Record<string, string>;
  csrfToken: string;
  nav?: NavData;
  pageTitle?: string;
  activeNav?: string;
  activeShelfId?: number | null;
  activeBookId?: number | null;
  activeChapterId?: number | null;
  activePageId?: number | null;
  breadcrumbs?: BreadcrumbItem[];
  [key: string]: unknown;
}

export interface CommentAuthor {
  id: number | null;
  name: string;
  slug: string | null;
  initials: string;
  hue: number;
  profile_url: string | null;
}

export interface CommentNode {
  id: number;
  local_id: number;
  parent_id: number | null;
  html: string;
  content_ref: string;
  archived: boolean;
  author: CommentAuthor;
  created_at: string | null;
  created_relative: string;
  updated_at: string | null;
  updated_relative: string;
  edited: boolean;
  can_edit: boolean;
  can_delete: boolean;
  can_archive: boolean;
  replies: CommentNode[];
}

export interface AttachmentItem {
  id: number;
  name: string;
  extension: string;
  external: boolean;
  order: number;
  url: string;
  download_url: string;
}

export interface MediaImageItem {
  id: number;
  name: string;
  url: string;
  thumb_url: string;
  uploaded_to: number;
  created_by: number | null;
}
