import { watchEffect, type Ref } from 'vue';
import type { AppColors, AppConfig } from '@/types/inertia';

/**
 * Applies instance-level colour overrides (Settings → Customization) as CSS
 * custom properties on <html>. Values are set through the CSSOM, which strict
 * CSP allows, and only after they pass a strict hex check.
 */

const HEX = /^#(?:[0-9a-f]{3}|[0-9a-f]{6})$/i;

const ENTITY_VARS: Array<[keyof AppColors, string]> = [
  ['shelf', '--entity-shelf'],
  ['book', '--entity-book'],
  ['chapter', '--entity-chapter'],
  ['page', '--entity-page'],
];

function setVar(name: string, value: string | null | undefined): void {
  const root = document.documentElement;
  if (value && HEX.test(value)) root.style.setProperty(name, value);
  else root.style.removeProperty(name);
}

export function useBrandColors(app: Ref<AppConfig | undefined>, isDark: Ref<boolean>): void {
  if (typeof document === 'undefined') return;
  watchEffect(() => {
    const colors = app.value?.colors;
    const primary = isDark.value ? (colors?.primaryDark ?? colors?.primary) : colors?.primary;
    for (const name of ['--primary', '--sidebar-primary', '--ring', '--sidebar-ring', '--link']) {
      setVar(name, primary);
    }
    for (const [key, name] of ENTITY_VARS) setVar(name, colors?.[key]);
  });
}
