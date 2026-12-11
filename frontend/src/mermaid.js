import mermaid from 'mermaid';

mermaid.initialize({
  startOnLoad: false,
  securityLevel: 'strict',
  htmlLabels: false,
  flowchart: { htmlLabels: false },
  suppressErrorRendering: true,
  maxTextSize: 64 * 1024,
  maxEdges: 500,
  logLevel: 'fatal',
  secure: ['secure', 'securityLevel', 'startOnLoad', 'htmlLabels', 'flowchart', 'maxTextSize', 'maxEdges'],
});

let sequence = 0;
const activeIds = new Set();
const NS = 'http://www.w3.org/2000/svg';
const elements = new Set(('svg g path rect circle ellipse line polyline polygon text tspan title desc ' +
  'defs marker clipPath mask linearGradient radialGradient stop').split(' '));
const geometry = new Set(('id class role aria-label aria-roledescription aria-labelledby aria-describedby ' +
  'viewBox width height x y x1 y1 x2 y2 cx cy r rx ry d points transform text-anchor dominant-baseline ' +
  'alignment-baseline font-family font-size font-weight dx dy dy2 lengthAdjust textLength ' +
  'markerWidth markerHeight markerUnits refX refY orient preserveAspectRatio offset').split(' '));
const paint = new Set('fill stroke stop-color color opacity stroke-width stroke-dasharray fill-opacity stroke-opacity'.split(' '));
const localRef = /^url\(#[\w:.-]+\)$/u;
const literal = /^(?:#[0-9a-f]{3,8}|[a-z]+|[-.\d%, ]+|rgba?\([\d.,% ]+\))$/iu;

function clean(source) {
  if (source.namespaceURI !== NS || !elements.has(source.localName)) return null;
  const node = document.createElementNS(NS, source.localName);
  for (const { name, value } of source.attributes) {
    if (/javascript\s*:|data\s*:/iu.test(value)) continue;
    if (geometry.has(name)
      || (paint.has(name) && literal.test(value))
      || (/^(?:marker-(?:start|mid|end)|mask|clip-path|fill|stroke)$/u.test(name) && localRef.test(value))) {
      node.setAttribute(name, value);
    }
  }
  for (const child of source.childNodes) {
    const next = child.nodeType === 1 ? clean(child)
      : child.nodeType === 3 ? document.createTextNode(child.textContent) : null;
    if (next) node.append(next);
  }
  return node;
}

function allocateDiagramId() {
  const existing = new Set(activeIds);
  for (const el of document.querySelectorAll('[id]')) {
    if (el.id) existing.add(el.id);
  }
  while (true) {
    const candidate = `ox-diagram-${++sequence}`;
    const wrapper = `d${candidate}`;
    const frame = `i${candidate}`;
    if (!existing.has(candidate) && !existing.has(wrapper) && !existing.has(frame)) {
      activeIds.add(candidate);
      activeIds.add(wrapper);
      activeIds.add(frame);
      return candidate;
    }
  }
}

export async function renderMermaid(code) {
  // Configuration is controlled by this module, never by document authors.
  // Click statements are unnecessary in a reader preview, and HTML labels
  // are rendered as text instead of entering Mermaid's measurement DOM.
  const source = code
    .replace(/^\s*---\r?\n[\s\S]*?\r?\n---[^\S\n]*(?:\r?\n|$)/u, '')
    .replace(/%%\{[\s\S]*?\}%%/gu, '')
    .replace(/^\s*click\s+.*$/gimu, '')
    .replace(/<(?=\/?[a-z!])/giu, '#60;');
  // Keep the layout engine in a measurable (but invisible) container.
  const sandbox = document.createElement('div');
  sandbox.className = 'ox-mermaid-measure';
  sandbox.setAttribute('aria-hidden', 'true');
  document.body.append(sandbox);
  const diagramId = allocateDiagramId();
  try {
    const { svg } = await mermaid.render(diagramId, source, sandbox);
    const parsed = new DOMParser().parseFromString(svg, 'image/svg+xml').documentElement;
    const safe = clean(parsed);
    if (!safe || safe.localName !== 'svg') throw new Error('Invalid diagram output');
    return safe;
  } finally {
    activeIds.delete(diagramId);
    activeIds.delete(`d${diagramId}`);
    activeIds.delete(`i${diagramId}`);
    sandbox.remove();
  }
}
