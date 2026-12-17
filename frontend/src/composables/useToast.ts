import { reactive } from 'vue';

export type ToastVariant = 'default' | 'success' | 'error' | 'warning';

export interface ToastItem {
  id: number;
  title: string;
  description?: string;
  variant: ToastVariant;
}

let nextId = 1;
const state = reactive<{ items: ToastItem[] }>({ items: [] });

export function pushToast(
  title: string,
  options: { description?: string; variant?: ToastVariant; duration?: number } = {},
): number {
  const id = nextId++;
  state.items.push({
    id,
    title,
    description: options.description,
    variant: options.variant ?? 'default',
  });
  const duration = options.duration ?? 4500;
  if (duration > 0) {
    window.setTimeout(() => dismissToast(id), duration);
  }
  return id;
}

export function dismissToast(id: number): void {
  const idx = state.items.findIndex((item) => item.id === id);
  if (idx !== -1) state.items.splice(idx, 1);
}

export function useToast() {
  return {
    toasts: state.items,
    toast: pushToast,
    dismiss: dismissToast,
    success: (title: string, description?: string) =>
      pushToast(title, { description, variant: 'success' }),
    error: (title: string, description?: string) =>
      pushToast(title, { description, variant: 'error', duration: 6500 }),
    warning: (title: string, description?: string) =>
      pushToast(title, { description, variant: 'warning', duration: 5500 }),
  };
}
