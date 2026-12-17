import { createApp, h, type DefineComponent } from 'vue';
import { createInertiaApp, router } from '@inertiajs/vue3';
import './css/app.css';
import { syncThemeFromServer } from '@/composables/useTheme';
import { pushToast } from '@/composables/useToast';
import { getCsrfToken } from '@/lib/utils';
import type { SharedProps } from '@/types/inertia';

interface PageModule {
  default: DefineComponent & { layout?: unknown };
}

const pages = import.meta.glob<PageModule>('./pages/**/*.vue');

function syncMetaCsrf(token?: string): void {
  if (!token) return;
  const meta = document.querySelector<HTMLMetaElement>('meta[name="csrf-token"]');
  if (meta) meta.content = token;
}

function showFlashToasts(props?: Partial<SharedProps>): void {
  const flash = props?.flash;
  if (!flash) return;
  if (flash.success) pushToast(flash.success, { variant: 'success' });
  if (flash.error) pushToast(flash.error, { variant: 'error' });
  if (flash.warning) pushToast(flash.warning, { variant: 'warning' });
  if (flash.info) pushToast(flash.info, { variant: 'default' });
}

router.on('before', (event) => {
  const csrf = getCsrfToken();
  if (csrf) {
    event.detail.visit.headers = {
      ...event.detail.visit.headers,
      'X-CSRF-TOKEN': csrf,
    };
  }
});

createInertiaApp({
  id: 'app',
  title: (title) => {
    const appName =
      document.querySelector<HTMLMetaElement>('meta[name="application-name"]')?.content || 'OxShelf';
    return title ? `${title} — ${appName}` : appName;
  },
  resolve: async (name) => {
    const loader = pages[`./pages/${name}.vue`];
    if (!loader) {
      throw new Error(`Unknown Inertia page component: ${name}`);
    }
    const mod = await loader();
    return mod.default;
  },
  setup({ el, App, props, plugin }) {
    const initial = props.initialPage.props as unknown as SharedProps;
    syncMetaCsrf(initial?.csrfToken);
    if (typeof initial?.app?.darkMode === 'boolean') {
      syncThemeFromServer(initial.app.darkMode);
    }
    showFlashToasts(initial);

    router.on('success', (event) => {
      const next = event.detail.page.props as unknown as SharedProps;
      syncMetaCsrf(next?.csrfToken);
      if (typeof next?.app?.darkMode === 'boolean') {
        syncThemeFromServer(next.app.darkMode);
      }
      showFlashToasts(next);
    });

    createApp({ render: () => h(App, props) })
      .use(plugin)
      .mount(el);
  },
  progress: {
    includeCSS: false,
    showSpinner: false,
    delay: 150,
  },
});
