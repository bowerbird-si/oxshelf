import { build } from 'esbuild';
import { mkdir, readFile, readdir, rm, writeFile } from 'node:fs/promises';
import { dirname, join, relative, resolve } from 'node:path';

const dist = resolve('../crates/oxshelf/public/dist');
const attribution = resolve('../crates/oxshelf/resources/licenses/editor-dist-js.txt');
const mermaidPatch = {
  name: 'oxshelf-mermaid-static-styles',
  setup(build) {
    build.onLoad({ filter: /[/\\]chunk-A2MGBORI\.mjs$/ }, async ({ path }) => {
      const contents = await readFile(path, 'utf8');
      const registration = /var elkLayoutLoaders = [\s\S]*?\}, "elkLayoutLoaders"\);/u;
      if (!registration.test(contents)) throw new Error('Recheck optional Mermaid layout loaders');
      // ELK is an optional dependency under EPL/GPL. Mermaid falls back to
      // Dagre when a document requests a layout that was not registered.
      return { contents: contents.replace(registration, '').replace('      ...elkLayoutLoaders()', ''), loader: 'js' };
    });
    build.onLoad({ filter: /[/\\]chunk-MDAHDJXZ\.mjs$/ }, async ({ path }) => {
      const contents = await readFile(path, 'utf8');
      const needle = `var ensureReducedMotionStyle = /* @__PURE__ */ __name((elem, diagramId) => {
  const node = elem.node();
  const svg = node?.ownerSVGElement ?? node?.closest?.("svg") ?? node;
  const scopeId = diagramId || svg?.getAttribute("id");
  if (!svg || !scopeId || svg.querySelector("style.edge-step-style")) {
    return;
  }
  const scope = \`#\${escapeCssIdentifier(scopeId)} \`;
  const style = svg.ownerDocument.createElementNS("http://www.w3.org/2000/svg", "style");
  style.setAttribute("class", "edge-step-style");
  style.textContent = \`@media (prefers-reduced-motion: reduce) { \${scope}.edge-step-dot, \${scope}.edge-step-highlight { display: none; } }\`;
  svg.appendChild(style);
}, "ensureReducedMotionStyle");`;
      if (contents.split(needle).length !== 2) throw new Error('Recheck Mermaid reduced-motion step-edge style injection');
      // Reduced-motion step-edge hiding lives in the static v2 stylesheet so
      // Mermaid never injects an unnonced <style> into the measurement SVG.
      return {
        contents: contents.replace(needle, 'var ensureReducedMotionStyle = /* @__PURE__ */ __name(() => {}, "ensureReducedMotionStyle");'),
        loader: 'js',
      };
    });
    build.onLoad({ filter: /[/\\]cytoscape[/\\]dist[/\\]cytoscape\.esm\.mjs$/ }, async ({ path }) => {
      const contents = await readFile(path, 'utf8');
      const needle = `    if (!stylesheetAlreadyExists) {
      var stylesheet = document.createElement('style');
      stylesheet.id = stylesheetId;
      stylesheet.textContent = '.' + className + ' { position: relative; }';
      head.insertBefore(stylesheet, head.children[0]); // first so lowest priority
    }`;
      if (contents.split(needle).length !== 2) throw new Error('Recheck Cytoscape runtime stylesheet injection');
      return { contents: contents.replace(needle, ''), loader: 'js' };
    });
    build.onLoad({ filter: /[/\\]d3-selection\.mjs$/ }, async ({ path }) => {
      const contents = await readFile(path, 'utf8');
      const entry = 'function selection_attr(name, value) {';
      if (contents.split(entry).length !== 2) throw new Error('Recheck Mermaid D3 attribute handling');
      // Keep style and external resource attributes inert, including when
      // callers pass a computed attribute name to the drawing helper.
      return {
        contents: contents.replace(entry, entry + `
  if (name === "style") name = "data-ox-mermaid-style";
  if (name === "href" || name === "xlink:href") name = "data-ox-mermaid-link";
`),
        loader: 'js',
      };
    });
    build.onLoad({ filter: /[/\\]mermaid\.core[/\\][^/\\]+\.mjs$/ }, async ({ path }) => {
      const contents = (await readFile(path, 'utf8'))
        // D3 sets style via setAttribute, which strict CSP blocks even for
        // empty strings. Retain the declarations only as inert data.
        .replace(/(\.attr|\.setAttribute)\("style"/gu, '$1("data-ox-mermaid-style"')
        .replace('img.src = node?.img ?? "";', 'throw new Error("Remote Mermaid images are disabled");');
      return { contents, loader: 'js' };
    });
    build.onLoad({ filter: /[/\\]mermaid\.core\.mjs$/ }, async ({ path }) => {
      let contents = await readFile(path, 'utf8');
      // These substitutions intentionally fail closed on upstream changes.
      // No authored Mermaid stylesheet or inline style attribute enters the
      // measurement DOM. The static v2 stylesheet supplies the diagram skin.
      for (const [needle, replacement] of [
        ['  const style1 = document.createElement("style");\n  style1.innerHTML = rules;\n  svg.insertBefore(style1, firstChild);', ''],
        ['enclosingDiv.attr("style", divStyle);', 'enclosingDiv.classed("ox-mermaid-font", true);'],
        ['let code2 = root.select(enclosingDivID_selector).node().innerHTML;', `
    const output = root.select(enclosingDivID_selector).node();
    for (const element of output.querySelectorAll("[style]")) element.removeAttribute("style");
    let code2 = output.innerHTML;`],

      ]) {
        if (contents.split(needle).length !== 2) throw new Error(`Recheck Mermaid CSP integration: ${needle}`);
        contents = contents.replace(needle, replacement);
      }
      return { contents, loader: 'js' };
    });
  },
};

const scalarPatch = {
  name: 'oxshelf-scalar-strict-csp',
  setup(build) {
    // OxShelf never ships in-product LLM/agent chat UI; stubbing the disabled
    // Agent Scalar module removes all AI SDK bytes from the self-hosted bundle.
    build.onResolve({ filter: /^@scalar\/agent-chat$/ }, () => ({
      path: 'oxshelf-scalar-agent-stub',
      namespace: 'oxshelf-stub',
    }));
    build.onLoad({ filter: /.*/, namespace: 'oxshelf-stub' }, () => ({
      contents: 'export const Chat = { name: "DisabledAgentChat", render() { return null; } };',
      loader: 'js',
    }));
    // Replace setAttribute("style", ...) in scrollbar probe with CSSOM properties
    // so style-src without 'unsafe-inline' never emits CSP violations.
    build.onLoad({ filter: /[/\\]@scalar[/\\]themes[/\\]dist[/\\]index\.js$/ }, async ({ path }) => {
      const contents = await readFile(path, 'utf8');
      const needle1 = 'parent.setAttribute("style", "width:30px;height:30px;overflow-y:scroll;");';
      const needle2 = 'child.setAttribute("style", "width:100%;height:40px");';
      if (contents.split(needle1).length !== 2 || contents.split(needle2).length !== 2) {
        throw new Error('Recheck Scalar scrollbar style probe patch');
      }
      return {
        contents: contents
          .replace(needle1, 'parent.style.width = "30px"; parent.style.height = "30px"; parent.style.overflowY = "scroll";')
          .replace(needle2, 'child.style.width = "100%"; child.style.height = "40px";'),
        loader: 'js',
      };
    });
    // Force Zod v4 jitless under strict CSP so Function("") is never probed.
    build.onLoad({ filter: /[/\\]zod[/\\]v4[/\\]core[/\\]util\.js$/ }, async ({ path }) => {
      const contents = await readFile(path, 'utf8');
      const needle = 'export const allowsEval = /* @__PURE__*/ cached(() => {';
      if (contents.split(needle).length !== 2) {
        throw new Error('Recheck Zod v4 allowsEval CSP patch');
      }
      return {
        contents: contents.replace(needle, 'export const allowsEval = /* @__PURE__*/ cached(() => { return false;'),
        loader: 'js',
      };
    });
    // Attach the request CSP nonce from <meta property="csp-nonce"> to Scalar's two Vue <style> blocks.
    build.onLoad({ filter: /[/\\]@scalar[/\\]api-reference[/\\]dist[/\\]components[/\\]ApiReference\.vue\.js$/ }, async ({ path }) => {
      let contents = await readFile(path, 'utf8');
      const nonceExpr = 'nonce: typeof document !== "undefined" ? document.head?.querySelector(\'meta[property="csp-nonce"]\')?.content || void 0 : void 0,';
      const needle1 = 'createBlock(resolveDynamicComponent("style"), {\n\t\t\t\t\tkey: 1,';
      const needle2 = 'createBlock(resolveDynamicComponent("style"), {\n\t\t\t\t\t"data-scalar-registered-theme": activeRegisteredTheme.value?.slug,';
      if (contents.split(needle1).length !== 2 || contents.split(needle2).length !== 2) {
        throw new Error('Recheck Scalar ApiReference.vue.js <style> nonce patch');
      }
      contents = contents
        .replace(needle1, `createBlock(resolveDynamicComponent("style"), {\n\t\t\t\t\tkey: 1,\n\t\t\t\t\t${nonceExpr}`)
        .replace(needle2, `createBlock(resolveDynamicComponent("style"), {\n\t\t\t\t\t${nonceExpr}\n\t\t\t\t\t"data-scalar-registered-theme": activeRegisteredTheme.value?.slug,`);
      return { contents, loader: 'js' };
    });
    // Avoid el.style.cssText string assignment in Vue's patchStyle under strict style-src-attr CSP.
    build.onLoad({ filter: /[/\\]@vue[/\\]runtime-dom[/\\]dist[/\\]runtime-dom\.esm-bundler\.js$/ }, async ({ path }) => {
      const contents = await readFile(path, 'utf8');
      const needle = '        style.cssText = next;';
      if (contents.split(needle).length !== 2) {
        throw new Error('Recheck Vue runtime-dom patchStyle cssText CSP patch');
      }
      const replacement = `        while (style.length > 0) style.removeProperty(style.item(0));
        for (const decl of next.split(";")) {
          const colon = decl.indexOf(":");
          if (colon > 0) setStyle(style, decl.slice(0, colon).trim(), decl.slice(colon + 1).trim());
        }`;
      return { contents: contents.replace(needle, replacement), loader: 'js' };
    });
    // Avoid inline style="--line-count:..." inside v-html highlighted code blocks under strict CSP.
    build.onLoad({ filter: /[/\\]@scalar[/\\]highlight[/\\]dist[/\\]compat[/\\]syntax-highlight\.js$/ }, async ({ path }) => {
      const contents = await readFile(path, 'utf8');
      const needle = 'const style = lineMode ? ` style="--line-count: ${count}; --line-digits: ${count.toString().length};"` : \'\';';
      if (contents.split(needle).length !== 2) {
        throw new Error('Recheck Scalar syntax-highlight inline style CSP patch');
      }
      const replacement = 'const style = lineMode ? ` data-line-count="${count}" data-line-digits="${count.toString().length}"` : \'\';';
      return { contents: contents.replace(needle, replacement), loader: 'js' };
    });
  },
};

const opts = {
  bundle: true, minify: true, format: 'esm', target: 'es2022',
  // Emit whitespace inside upstream template literals as JS escapes so
  // generated files pass git diff --check without changing their values.
  supported: { 'template-literal': false },
  outdir: dist, legalComments: 'none', metafile: true, write: false,
};
const results = await Promise.all([
  build({ ...opts, entryPoints: { mermaid: 'src/mermaid.js' }, splitting: true,
    chunkNames: 'mermaid-chunk-[hash]', plugins: [mermaidPatch] }),
  build({ ...opts, entryPoints: { scalar: 'src/scalar.js' },
    define: { 'process.env.NODE_ENV': '"production"' }, plugins: [scalarPatch] }),
]);

// Fail the build if any emitted Mermaid bundle tries to inject a runtime <style>.
for (const file of results[0].outputFiles) {
  const code = Buffer.from(file.contents).toString('utf8');
  if (/createElement(?:NS)?\([^)]*["']style["']/u.test(code)) {
    throw new Error(`Unexpected runtime <style> creation in emitted Mermaid asset ${file.path}`);
  }
}

const packageInputs = new Map();
const parserInputs = new Set();
function registerInput(input) {
  if (!input.includes('node_modules/')) return;
  if (input.includes('node_modules/@mermaid-js/parser/') && input.endsWith('.mjs')) parserInputs.add(input);
  const match = input.match(/^(.*node_modules\/(?:@[^/]+\/)?[^/]+)\//u);
  if (match) {
    if (!packageInputs.has(match[1])) packageInputs.set(match[1], new Set());
    packageInputs.get(match[1]).add(input);
  }
}
for (const { metafile } of results) {
  for (const output of Object.values(metafile.outputs)) {
    for (const [input, { bytesInOutput }] of Object.entries(output.inputs)) {
      if (!bytesInOutput) continue;
      registerInput(input);
    }
  }
}
// Include every npm package bundled into the Vite Inertia/Vue/TipTap app.
const viteInputs = JSON.parse(await readFile('node_modules/.vite-runtime-inputs.json', 'utf8'));
for (const input of viteInputs) {
  registerInput(input);
}

function extractEmbeddedNotices(source) {
  const notices = [];
  for (const match of source.matchAll(/\/\*[\s\S]{0,2000}?\*\//gu)) {
    const text = match[0].trim();
    const isBang = text.startsWith('/*!');
    const legal = /(?:copyright\b|permission is hereby granted|licensed under|released under|\bmit license\b|\bapache license\b|\bbsd\b|\bisc license\b)/iu.test(text);
    if (!legal) continue;
    if (!isBang && /@(?:param|returns|see|example)\b/u.test(text)) continue;
    notices.push(text);
  }
  const lines = source.split('\n');
  for (let i = 0; i < lines.length; i++) {
    if (!lines[i].trim().startsWith('//')) continue;
    const block = [];
    while (i < lines.length && lines[i].trim().startsWith('//')) {
      block.push(lines[i].trim());
      i++;
    }
    i--;
    const joined = block.join('\n');
    if (joined.includes('\\copyright') || joined.includes('\\textcopyright')) continue;
    if (/(?:copyright\b|\bisc license\b|\bmit license\b|apache 2 license|adapted from )/iu.test(joined)) {
      notices.push(joined);
    }
  }
  return notices;
}

const texts = [];
const licenseId = (pkg) => pkg.license ?? (pkg.name === 'khroma' && pkg.version === '2.1.0' ? 'MIT' : null);
for (const [dir, inputs] of packageInputs.entries()) {
  const pkg = JSON.parse(await readFile(join(dir, 'package.json'), 'utf8'));
  const files = (await readdir(dir)).filter((file) => /^(?:licen[cs]e|copying|notice|third_party_notices)(?:\.|$)/iu.test(file));
  let body;
  if (!files.length) {
    const fallback = join('licenses', `${pkg.name.replace('/', '+')}@${pkg.version}.txt`);
    try {
      body = await readFile(fallback, 'utf8');
    } catch (error) {
      if (error.code !== 'ENOENT') throw error;
      throw new Error(`Verbatim license required for ${pkg.name}@${pkg.version} (expected ${fallback})`);
    }
  } else {
    const license = await Promise.all(files.sort().map(async (file) =>
      `--- ${file} ---\n${await readFile(join(dir, file), 'utf8')}`));
    body = license.join('\n');
  }
  const embeddedNotices = new Set();
  for (const input of [...inputs].sort()) {
    if (!/\.(?:[cm]?js|css)$/u.test(input)) continue;
    const raw = await readFile(input, 'utf8');
    for (const notice of extractEmbeddedNotices(raw)) {
      embeddedNotices.add(notice);
    }
  }
  if (embeddedNotices.size) {
    body = `${body.trimEnd()}\n\n--- embedded source notices ---\n${[...embeddedNotices].join('\n\n')}\n`;
  }
  texts.push([`${pkg.name}@${pkg.version} (${licenseId(pkg)})`, body]);
}
// The Mermaid parser's published core module is itself an npm bundle.
// esbuild sees that entire module as one input, so inventory the embedded
// packages from its pinned source map as well.
const embedded = new Set();
for (const input of parserInputs) {
  const map = JSON.parse(await readFile(`${input}.map`, 'utf8'));
  for (const source of map.sources) {
    const match = source.match(/\.pnpm\/((?:@[^+]+\+)?[^@/]+)@([^/_]+)(?:_[^/]+)?\/node_modules\//u);
    if (match) embedded.add(`${match[1].replace('+', '/')}@${match[2]}`);
  }
}
for (const name of embedded) {
  if (texts.some(([label]) => label.startsWith(`${name} (`))) continue;
  const license = await readFile(join('licenses', `${name.replace('/', '+')}.txt`), 'utf8');
  // Additional prebundled packages in the pinned core module are MIT.
  texts.push([`${name} (MIT)`, license]);
}
await mkdir(dirname(attribution), { recursive: true });
await writeFile(attribution, [
  'Runtime packages contributing bytes to the OxShelf Inertia/Vue app, TipTap editor, Mermaid, and Scalar API Reference bundles.',
  'Generated by frontend/build-editor.mjs from Vite and esbuild metadata and pinned npm package licenses.',
  '',
  ...texts.sort(([a], [b]) => a < b ? -1 : a > b ? 1 : 0).map(([name, text]) => `===== ${name} =====\n${text}\n`),
  'End of runtime inventory.',
  '',
].join('\n').replaceAll('\r\n', '\n').replace(/[ \t]+$/gmu, ''));
await mkdir(dist, { recursive: true });
for (const name of await readdir(dist)) {
  if (/^mermaid-chunk-[A-Z0-9]+\.js$/u.test(name)) await rm(join(dist, name));
}
for (const { outputFiles } of results) {
  for (const file of outputFiles) {
    await writeFile(file.path, file.contents);
  }
}
console.log(`Built ${results.flatMap((build) => build.outputFiles).length} JS assets from ${relative(process.cwd(), dist)} with ${texts.length} attributed runtime packages.`);
