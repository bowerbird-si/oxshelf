/// <reference types="vite/client" />

declare module '*.vue' {
  import type { DefineComponent } from 'vue';
  const component: DefineComponent<Record<string, unknown>, Record<string, unknown>, unknown>;
  export default component;
}

declare module '@/editor-schema.js' {
  import type { AnyExtension } from '@tiptap/core';
  export class RawJson {
    raw: string;
    constructor(raw: string);
  }
  export function stringifyLosslessJson(value: unknown): string;
  export function parseLosslessJson(text: string): unknown;
  export function safeUrl(value: unknown, link?: boolean): string | null;
  export function schemaExtensions(renderMermaid?: unknown): AnyExtension[];
  export function toEditor(value: unknown, parent?: string): unknown;
  export function toWire(node: Record<string, unknown>, parentType?: string): unknown;
}
