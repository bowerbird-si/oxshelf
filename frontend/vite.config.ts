import { writeFileSync } from 'node:fs';
import { relative, resolve } from 'node:path';
import tailwindcss from '@tailwindcss/vite';
import vue from '@vitejs/plugin-vue';
import { defineConfig, type Plugin } from 'vite';

/**
 * Avoid `el.style.cssText = next` inside Vue's runtime-dom so strict CSP
 * `style-src-attr` policies never report violations on dynamic style strings.
 */
function vueStrictCspPlugin(): Plugin {
  const needle = '        style.cssText = next;';
  const replacement = `        while (style.length > 0) style.removeProperty(style.item(0));
        for (const decl of next.split(";")) {
          const colon = decl.indexOf(":");
          if (colon > 0) setStyle(style, decl.slice(0, colon).trim(), decl.slice(colon + 1).trim());
        }`;
  return {
    name: 'oxshelf-vue-strict-csp',
    enforce: 'pre',
    transform(code, id) {
      if (id.includes('@vue/runtime-dom') && code.includes(needle)) {
        return {
          code: code.replace(needle, replacement),
          map: null,
        };
      }
      return null;
    },
  };
}

/**
 * Records every node_modules input contributing bytes to the Vite bundle so
 * `build-editor.mjs` emits a complete verbatim runtime license inventory.
 */
function recordRuntimeInputsPlugin(): Plugin {
  const rootDir = import.meta.dirname;
  return {
    name: 'oxshelf-record-runtime-inputs',
    generateBundle(_options, bundle) {
      const inputs = new Set<string>();
      for (const item of Object.values(bundle)) {
        if (item.type === 'chunk') {
          for (const id of item.moduleIds) {
            const clean = id.split('?')[0];
            if (clean.includes('node_modules/')) {
              inputs.add(relative(rootDir, clean).replaceAll('\\', '/'));
            }
          }
        } else if (item.type === 'asset') {
          for (const orig of item.originalFileNames ?? []) {
            if (orig.includes('node_modules/')) {
              inputs.add(orig.replaceAll('\\', '/'));
            }
          }
        }
      }
      writeFileSync(
        resolve(rootDir, 'node_modules/.vite-runtime-inputs.json'),
        JSON.stringify([...inputs].sort(), null, 2),
      );
    },
  };
}

export default defineConfig({
  plugins: [vueStrictCspPlugin(), vue(), tailwindcss(), recordRuntimeInputsPlugin()],
  resolve: {
    alias: {
      '@': resolve(import.meta.dirname, 'src'),
    },
  },
  base: './',
  build: {
    outDir: resolve(import.meta.dirname, '../crates/oxshelf/public/dist/app'),
    emptyOutDir: true,
    manifest: 'manifest.json',
    sourcemap: false,
    target: 'es2022',
    chunkSizeWarningLimit: 1200,
    rollupOptions: {
      input: {
        app: resolve(import.meta.dirname, 'src/app.ts'),
      },
      output: {
        entryFileNames: 'assets/[name]-[hash].js',
        chunkFileNames: 'assets/[name]-[hash].js',
        assetFileNames: 'assets/[name]-[hash][extname]',
      },
    },
  },
});
