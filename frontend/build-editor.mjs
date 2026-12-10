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

const opts = {
  bundle: true, minify: true, format: 'esm', target: 'es2022',
  // Emit whitespace inside upstream template literals as JS escapes so
  // generated files pass git diff --check without changing their values.
  supported: { 'template-literal': false },
  outdir: dist, legalComments: 'none', metafile: true, write: false,
};
const results = await Promise.all([
  build({ ...opts, entryPoints: { editor: 'src/editor.js' } }),
  build({ ...opts, entryPoints: { mermaid: 'src/mermaid.js' }, splitting: true,
    chunkNames: 'mermaid-chunk-[hash]', plugins: [mermaidPatch] }),
]);

const packages = new Set();
const parserInputs = new Set();
for (const { metafile } of results) {
  for (const output of Object.values(metafile.outputs)) {
    for (const [input, { bytesInOutput }] of Object.entries(output.inputs)) {
      if (!bytesInOutput || !input.includes('node_modules/')) continue;
      if (input.includes('node_modules/@mermaid-js/parser/') && input.endsWith('.mjs')) parserInputs.add(input);
      const match = input.match(/^(.*node_modules\/(?:@[^/]+\/)?[^/]+)\//u);
      if (match) packages.add(match[1]);
    }
  }
}
const texts = [];
const licenseId = (pkg) => pkg.license ?? (pkg.name === 'khroma' && pkg.version === '2.1.0' ? 'MIT' : null);
for (const dir of packages) {
  const pkg = JSON.parse(await readFile(join(dir, 'package.json'), 'utf8'));
  const files = (await readdir(dir)).filter((file) => /^(?:licen[cs]e|copying|notice|third_party_notices)(?:\.|$)/iu.test(file));
  if (!files.length) {
    const fallback = join('licenses', `${pkg.name.replace('/', '+')}@${pkg.version}.txt`);
    try {
      texts.push([`${pkg.name}@${pkg.version} (${licenseId(pkg)})`, await readFile(fallback, 'utf8')]);
    } catch (error) {
      if (error.code !== 'ENOENT') throw error;
      throw new Error(`Verbatim license required for ${pkg.name}@${pkg.version} (expected ${fallback})`);
    }
  } else {
    const license = await Promise.all(files.sort().map(async (file) =>
      `--- ${file} ---\n${await readFile(join(dir, file), 'utf8')}`));
    texts.push([`${pkg.name}@${pkg.version} (${licenseId(pkg)})`, license.join('\n')]);
  }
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
  'Runtime packages contributing bytes to the OxShelf v2 editor and Mermaid bundles.',
  'Generated by frontend/build-editor.mjs from esbuild metadata and pinned npm package licenses.',
  '',
  ...texts.sort(([a], [b]) => a < b ? -1 : a > b ? 1 : 0).map(([name, text]) => `===== ${name} =====\n${text}\n`),
  'End of runtime inventory.',
  '',
].join('\n').replaceAll('\r\n', '\n'));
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
