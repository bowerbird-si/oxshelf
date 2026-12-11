import { createApiReference } from '@scalar/api-reference';
import '@scalar/api-reference/style.css';

function mountScalar() {
  const root = document.getElementById('ox-scalar-root');
  if (!root) return;
  const rawSpecUrl = root.getAttribute('data-spec-url') || '';
  const rawServerUrl = root.getAttribute('data-server-url') || '';
  let specUrl;
  try {
    const resolved = new URL(rawSpecUrl, window.location.origin);
    if (resolved.origin !== window.location.origin) {
      return;
    }
    specUrl = resolved.toString();
  } catch {
    return;
  }

  let servers;
  if (rawServerUrl) {
    try {
      const resolvedServer = new URL(rawServerUrl, window.location.origin);
      if (resolvedServer.origin === window.location.origin) {
        servers = [{ url: resolvedServer.toString().replace(/\/+$/u, ''), description: 'Current OxShelf instance' }];
      }
    } catch {
      servers = undefined;
    }
  }

  createApiReference(root, {
    url: specUrl,
    servers,
    proxyUrl: '',
    withDefaultFonts: false,
    telemetry: false,
    hideClientButton: true,
    agent: { disabled: true },
    showDeveloperTools: 'never',
    persistAuth: false,
    defaultOpenFirstTag: true,
  });
}

if (document.readyState === 'loading') {
  document.addEventListener('DOMContentLoaded', mountScalar, { once: true });
} else {
  mountScalar();
}
