import { ref } from 'vue';
import { apiJson } from '@/lib/utils';

const isDark = ref(
  typeof document !== 'undefined' && document.documentElement.classList.contains('dark'),
);

export function syncThemeFromServer(dark: boolean): void {
  isDark.value = dark;
  if (typeof document !== 'undefined') {
    document.documentElement.classList.toggle('dark', dark);
  }
}

export function useTheme() {
  async function toggleTheme(): Promise<void> {
    const next = !isDark.value;
    syncThemeFromServer(next);
    try {
      await apiJson('/ajax/ui/preferences/theme', {
        method: 'POST',
        body: { dark: next },
      });
    } catch {
      // Keep visual state responsive even on transient network errors.
    }
  }

  return {
    isDark,
    toggleTheme,
    setTheme: syncThemeFromServer,
  };
}
