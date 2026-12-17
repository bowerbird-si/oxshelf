import { mountUrl } from './utils'

interface MermaidModule {
  renderMermaid: (code: string, options?: { dark?: boolean }) => Promise<SVGElement>
  default?: {
    initialize: (cfg: Record<string, unknown>) => void
    render: (id: string, code: string) => Promise<{ svg: string }>
  }
}

let loaderPromise: Promise<MermaidModule> | null = null
let seq = 0

function loadMermaidModule(): Promise<MermaidModule> {
  if (!loaderPromise) {
    const src = mountUrl('/dist/mermaid.js')
    loaderPromise = import(/* @vite-ignore */ src) as Promise<MermaidModule>
  }
  return loaderPromise
}

/**
 * Lazy-loads OxShelf's strict-CSP bundled Mermaid runtime and returns a
 * sanitized SVG element ready to attach to the DOM.
 */
export async function renderMermaidSvg(code: string): Promise<SVGElement> {
  const source = code.trim()
  if (!source) {
    throw new Error('Empty Mermaid diagram.')
  }
  const mod = await loadMermaidModule()
  const dark = document.documentElement.classList.contains('dark')
  if (typeof mod.renderMermaid === 'function') {
    return mod.renderMermaid(source, { dark })
  }
  const api = mod.default
  if (!api) {
    throw new Error('Mermaid runtime unavailable.')
  }
  api.initialize({
    startOnLoad: false,
    securityLevel: 'strict',
    theme: dark ? 'dark' : 'default',
    fontFamily: 'inherit',
  })
  const id = `ox-mermaid-${++seq}`
  const { svg } = await api.render(id, source)
  const doc = new DOMParser().parseFromString(svg, 'image/svg+xml')
  const root = doc.documentElement
  if (!root || root.nodeName.toLowerCase() !== 'svg') {
    throw new Error('Mermaid produced invalid SVG output.')
  }
  return document.importNode(root, true) as unknown as SVGElement
}
