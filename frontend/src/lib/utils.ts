import { type ClassValue, clsx } from 'clsx';
import { twMerge } from 'tailwind-merge';

export function cn(...inputs: ClassValue[]): string {
  return twMerge(clsx(inputs));
}

export function getCsrfToken(): string {
  const meta = document.querySelector<HTMLMetaElement>('meta[name="csrf-token"]');
  return meta?.content ?? '';
}

export function getMountPath(): string {
  const meta = document.querySelector<HTMLMetaElement>('meta[name="oxshelf-mount"]');
  return (meta?.content ?? '').replace(/\/+$/, '');
}

export function mountUrl(path: string): string {
  if (!path) return getMountPath() || '/';
  if (/^https?:\/\//i.test(path)) return path;
  const mount = getMountPath();
  const normalized = path.startsWith('/') ? path : `/${path}`;
  if (mount && (normalized === mount || normalized.startsWith(`${mount}/`))) {
    return normalized;
  }
  return `${mount}${normalized}`;
}

export async function apiJson<T = unknown>(
  path: string,
  options: {
    method?: string;
    body?: unknown;
    formData?: FormData;
    signal?: AbortSignal;
  } = {},
): Promise<T> {
  const method = options.method ?? 'GET';
  const headers: Record<string, string> = {
    Accept: 'application/json',
    'X-Requested-With': 'XMLHttpRequest',
  };
  if (method !== 'GET' && method !== 'HEAD') {
    headers['X-CSRF-TOKEN'] = getCsrfToken();
  }
  let body: BodyInit | undefined;
  if (options.formData) {
    body = options.formData;
  } else if (options.body !== undefined) {
    headers['Content-Type'] = 'application/json';
    body = JSON.stringify(options.body);
  }
  const response = await fetch(mountUrl(path), {
    method,
    headers,
    body,
    credentials: 'same-origin',
    signal: options.signal,
  });
  const text = await response.text();
  let parsed: unknown = null;
  if (text) {
    try {
      parsed = JSON.parse(text);
    } catch {
      parsed = { message: text };
    }
  }
  if (!response.ok) {
    const err = new Error(
      (parsed as { message?: string } | null)?.message || `Request failed (${response.status})`,
    ) as Error & { status: number; data: unknown };
    err.status = response.status;
    err.data = parsed;
    throw err;
  }
  return parsed as T;
}

const HUE_CLASSES = [
  'bg-blue-600 text-white dark:bg-blue-500',
  'bg-emerald-600 text-white dark:bg-emerald-500',
  'bg-amber-600 text-white dark:bg-amber-500',
  'bg-violet-600 text-white dark:bg-violet-500',
  'bg-rose-600 text-white dark:bg-rose-500',
  'bg-cyan-600 text-white dark:bg-cyan-500',
];

const HUE_SOFT_CLASSES = [
  'bg-blue-500/12 text-blue-700 dark:bg-blue-400/15 dark:text-blue-300',
  'bg-emerald-500/12 text-emerald-700 dark:bg-emerald-400/15 dark:text-emerald-300',
  'bg-amber-500/12 text-amber-700 dark:bg-amber-400/15 dark:text-amber-300',
  'bg-violet-500/12 text-violet-700 dark:bg-violet-400/15 dark:text-violet-300',
  'bg-rose-500/12 text-rose-700 dark:bg-rose-400/15 dark:text-rose-300',
  'bg-cyan-500/12 text-cyan-700 dark:bg-cyan-400/15 dark:text-cyan-300',
];

export function avatarHueClass(hue: number): string {
  return HUE_CLASSES[Math.abs(hue) % HUE_CLASSES.length] ?? HUE_CLASSES[0];
}

export function softHueClass(hue: number): string {
  return HUE_SOFT_CLASSES[Math.abs(hue) % HUE_SOFT_CLASSES.length] ?? HUE_SOFT_CLASSES[0];
}
