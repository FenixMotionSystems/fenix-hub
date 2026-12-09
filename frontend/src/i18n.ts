/**
 * Tiny language layer for the shared UI.
 *
 * FenixHub had no i18n yet: every string was Spanish-only. New interface text
 * is authored here in Spanish *and* English (the product's native language is
 * Spanish, so `es` is the reference) and picked from the WebView language.
 * Keeping the strings in one table is what makes "born in both languages" a
 * rule instead of a promise.
 */

export type Lang = 'es' | 'en';

const MESSAGES = {
  es: {
    'copy.button': 'Copiar',
    'copy.title': 'Copiar al portapapeles',
    'copy.text': 'Texto copiado al portapapeles',
    'copy.image': 'Imagen copiada al portapapeles',
    'copy.file': 'Archivo copiado al portapapeles',
    'copy.folder': 'Carpeta copiada al portapapeles',
    'copy.folder_hint': 'Carpeta extraída y copiada al portapapeles',
    'copy.failed': 'No se pudo copiar: {error}',
    'copy.incomplete': 'La copia llegó incompleta. Inténtalo de nuevo.',
    'publish.ended_lifetime': 'Emisión finalizada a los 5 minutos por seguridad.',
    'publish.ended_network': 'La red ha cambiado. Emisión detenida.',
    'drag.failed': 'No se pudo arrastrar: {error}',
  },
  en: {
    'copy.button': 'Copy',
    'copy.title': 'Copy to clipboard',
    'copy.text': 'Text copied to clipboard',
    'copy.image': 'Image copied to clipboard',
    'copy.file': 'File copied to clipboard',
    'copy.folder': 'Folder copied to clipboard',
    'copy.folder_hint': 'Folder extracted and copied to clipboard',
    'copy.failed': 'Could not copy: {error}',
    'copy.incomplete': 'The copy arrived incomplete. Try again.',
    'publish.ended_lifetime': 'Sharing stopped after 5 minutes for safety.',
    'publish.ended_network': 'The network changed. Sharing stopped.',
    'drag.failed': 'Could not start the drag: {error}',
  },
} as const;

export type MessageKey = keyof typeof MESSAGES.es;

const STORAGE_KEY = 'fenixhub.lang';

function detectLang(): Lang {
  try {
    const stored = window.localStorage.getItem(STORAGE_KEY);
    if (stored === 'es' || stored === 'en') return stored;
  } catch {
    // Private mode / storage disabled: fall through to the browser language.
  }
  const browser = (navigator.language || '').toLowerCase();
  return browser.startsWith('es') ? 'es' : 'en';
}

let current: Lang = detectLang();

export function lang(): Lang {
  return current;
}

export function setLang(next: Lang): void {
  current = next;
  try {
    window.localStorage.setItem(STORAGE_KEY, next);
  } catch {
    // Not fatal: the language only needs to survive this session.
  }
}

export function t(key: MessageKey, vars?: Record<string, string | number>): string {
  const template: string = MESSAGES[current][key] ?? MESSAGES.es[key];
  if (!vars) return template;
  return template.replace(/\{(\w+)\}/g, (match, name: string) =>
    name in vars ? String(vars[name]) : match,
  );
}
