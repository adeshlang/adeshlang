import type { FontFamily } from './ipc/generated/FontFamily';
import type { Settings } from './ipc/generated/Settings';
import type { Theme } from './ipc/generated/Theme';

export const DEFAULT_SETTINGS: Settings = {
  theme: 'dark',
  font_size: 14,
  font_family: 'cascadia',
  font_ligatures: true,
  line_height: 1.55,
  word_wrap: false,
  tab_size: 4,
  insert_spaces: true,
  line_numbers: true,
  highlight_active_line: true,
  bracket_matching: true,
  auto_close_brackets: true,
  fold_gutter: true,
  show_whitespace: false,
  format_on_save: false,
  trim_trailing_whitespace_on_save: false,
  insert_final_newline_on_save: false,
  auto_save: 'off',
  auto_save_delay_ms: 1000,
  show_status_bar: true,
  terminal_font_size: 13,
  terminal_cursor_blink: true,
  ai_provider: 'ollama',
  ai_model: 'adesh-coder-0.5b-q4_0',
  ai_base_url: 'http://localhost:11434',
  ai_api_key_env: '',
  ai_mode: 'local',
  ai_default_agent: 'syntax',
  ai_temperature: 0.2,
  ai_max_tokens: 2048,
  ai_include_active_file: true,
  ai_include_diagnostics: true,
  ai_stream_output: true,
  ai_allow_cloud_fallback: false,
  ai_custom_instructions: '',
  ai_panel_width: 360,
};

export interface ThemeMeta {
  readonly id: Theme;
  readonly label: string;
  readonly isLight: boolean;
  readonly swatch: string;
  readonly bg: string;
}

export interface FontMeta {
  readonly id: FontFamily;
  readonly label: string;
  readonly css: string;
}

export const THEMES: readonly ThemeMeta[] = [
  { id: 'dark', label: 'Ember Dark', isLight: false, swatch: '#f5a85d', bg: '#15181c' },
  { id: 'midnight', label: 'Cobalt Midnight', isLight: false, swatch: '#5ec8ff', bg: '#0f1624' },
  { id: 'forest', label: 'Nordic Pine', isLight: false, swatch: '#6ee7b7', bg: '#111c1a' },
  { id: 'obsidian', label: 'Graphite Vivid', isLight: false, swatch: '#c084fc', bg: '#141418' },
  { id: 'light', label: 'Paper Light', isLight: true, swatch: '#c25e1a', bg: '#faf8f3' },
  { id: 'daylight', label: 'Daylight Crisp', isLight: true, swatch: '#1d5fd6', bg: '#ffffff' },
];

export const FONTS: readonly FontMeta[] = [
  { id: 'cascadia', label: 'Cascadia Code', css: '"Cascadia Code", "Cascadia Mono", Consolas, monospace' },
  { id: 'jetbrains', label: 'JetBrains Mono', css: '"JetBrains Mono", "Cascadia Code", Consolas, monospace' },
  { id: 'fira', label: 'Fira Code', css: '"Fira Code", "Cascadia Code", Consolas, monospace' },
  { id: 'source_code', label: 'Source Code Pro', css: '"Source Code Pro", "Cascadia Mono", Consolas, monospace' },
  { id: 'consolas', label: 'Consolas', css: 'Consolas, "Cascadia Mono", "Courier New", monospace' },
  { id: 'ibm_plex', label: 'IBM Plex Mono', css: '"IBM Plex Mono", "Cascadia Code", Consolas, monospace' },
  { id: 'system_mono', label: 'System Mono', css: 'ui-monospace, "SFMono-Regular", Menlo, Consolas, monospace' },
];

export function isLightTheme(theme: Theme): boolean {
  return THEMES.find(t => t.id === theme)?.isLight ?? false;
}

export function themeLabel(theme: Theme): string {
  return THEMES.find(t => t.id === theme)?.label ?? 'Ember Dark';
}

export function nextTheme(theme: Theme): Theme {
  const index = THEMES.findIndex(t => t.id === theme);
  return THEMES[(index + 1) % THEMES.length].id;
}

export function fontStack(font: FontFamily): string {
  return FONTS.find(f => f.id === font)?.css ?? FONTS[0].css;
}
