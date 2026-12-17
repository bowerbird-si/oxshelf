import { computed } from 'vue';
import { usePage } from '@inertiajs/vue3';
import type { SharedProps } from '@/types/inertia';

export function useAuth() {
  const page = usePage<SharedProps>();
  const auth = computed(() => page.props.auth);
  const user = computed(() => page.props.auth?.user ?? null);
  const isGuest = computed(() => page.props.auth?.isGuest ?? true);
  const app = computed(() => page.props.app);

  function can(permission: string): boolean {
    return Boolean(page.props.auth?.permissions?.[permission]);
  }

  return {
    auth,
    user,
    isGuest,
    app,
    can,
  };
}
