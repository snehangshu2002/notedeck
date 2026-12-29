/**
 * Fenced code block & standalone editor language registry.
 * Uses only already-bundled `@codemirror/legacy-modes` and `@codemirror/lang-markdown`.
 */

import { StreamLanguage } from '@codemirror/language';
import { commonmarkLanguage } from '@codemirror/lang-markdown';

import { javascript, json, typescript } from '@codemirror/legacy-modes/mode/javascript';
import { python } from '@codemirror/legacy-modes/mode/python';
import { rust } from '@codemirror/legacy-modes/mode/rust';
import { yaml } from '@codemirror/legacy-modes/mode/yaml';
import { toml } from '@codemirror/legacy-modes/mode/toml';
import { shell } from '@codemirror/legacy-modes/mode/shell';
import { powerShell } from '@codemirror/legacy-modes/mode/powershell';
import { standardSQL } from '@codemirror/legacy-modes/mode/sql';
import { html, xml } from '@codemirror/legacy-modes/mode/xml';
import { css, sCSS } from '@codemirror/legacy-modes/mode/css';
import { go } from '@codemirror/legacy-modes/mode/go';
import { c, cpp, csharp, java, kotlin } from '@codemirror/legacy-modes/mode/clike';
import { ruby } from '@codemirror/legacy-modes/mode/ruby';
import { swift } from '@codemirror/legacy-modes/mode/swift';
import { r } from '@codemirror/legacy-modes/mode/r';
import { lua } from '@codemirror/legacy-modes/mode/lua';
import { diff } from '@codemirror/legacy-modes/mode/diff';
import { dockerFile } from '@codemirror/legacy-modes/mode/dockerfile';
import { properties } from '@codemirror/legacy-modes/mode/properties';
import { stex } from '@codemirror/legacy-modes/mode/stex';
import { simpleMode } from '@codemirror/legacy-modes/mode/simple-mode';

const phpMode = simpleMode({
  start: [
    { regex: /<\?(?:php|=)?|\?>/, token: 'meta' },
    { regex: /"(?:\\.|[^"\\])*"/, token: 'string' },
    { regex: /'(?:\\.|[^'\\])*'/, token: 'string' },
    { regex: /\/\/.*|#.*$/, token: 'comment' },
    { regex: /\/\*/, token: 'comment', next: 'comment' },
    { regex: /\$[a-zA-Z_\x7f-\xff][a-zA-Z0-9_\x7f-\xff]*/, token: 'variableName' },
    { regex: /\b(?:true|false|null|TRUE|FALSE|NULL)\b/, token: 'atom' },
    {
      regex:
        /\b(?:abstract|and|array|as|break|callable|case|catch|class|clone|const|continue|declare|default|die|do|echo|else|elseif|empty|enddeclare|endfor|endforeach|endif|endswitch|endwhile|enum|eval|exit|extends|final|finally|fn|for|foreach|function|global|goto|if|implements|include|include_once|instanceof|insteadof|interface|isset|list|match|namespace|new|or|print|private|protected|public|readonly|require|require_once|return|static|switch|throw|trait|try|unset|use|var|while|xor|yield)\b/,
      token: 'keyword',
    },
    { regex: /\b(?:int|float|string|bool|void|mixed|never|object|iterable|self|parent)\b/, token: 'typeName' },
    { regex: /0x[a-fA-F0-9_]+|\b\d[\d_]*(?:\.\d[\d_]*)?(?:[eE][+-]?\d+)?\b/, token: 'number' },
    { regex: /->|::|=>|[+\-*/%=&|^!<>?:.@]+/, token: 'operator' },
  ],
  comment: [
    { regex: /\*\//, token: 'comment', next: 'start' },
    { regex: /[^*]+|\*/, token: 'comment' },
  ],
});

const graphqlMode = simpleMode({
  start: [
    { regex: /#.*$/, token: 'comment' },
    { regex: /"""/, token: 'string', next: 'triple' },
    { regex: /"(?:\\.|[^"\\])*"/, token: 'string' },
    { regex: /\$[a-zA-Z_][a-zA-Z0-9_]*/, token: 'variableName' },
    { regex: /@[a-zA-Z_][a-zA-Z0-9_]*/, token: 'meta' },
    { regex: /\b(?:true|false|null)\b/, token: 'atom' },
    {
      regex:
        /\b(?:query|mutation|subscription|fragment|on|type|interface|union|enum|input|scalar|schema|extend|implements|directive|repeatable)\b/,
      token: 'keyword',
    },
    { regex: /\b(?:Int|Float|String|Boolean|ID)\b/, token: 'typeName' },
    { regex: /-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?/, token: 'number' },
    { regex: /\.\.\.|[=!:|&]+/, token: 'operator' },
  ],
  triple: [
    { regex: /"""/, token: 'string', next: 'start' },
    { regex: /[^"]+/, token: 'string' },
    { regex: /"/, token: 'string' },
  ],
});

/**
 * Curated list shown in the code block language selector dropdown.
 * Each entry has a canonical fence `id`, display `label`, `aliases`, and a lazy `build()` fn.
 */
export const CODE_LANGUAGES = [
  { id: '', label: 'Plain text', aliases: ['plain', 'plaintext', 'text', 'txt', 'none'], build: null },
  { id: 'javascript', label: 'JavaScript', aliases: ['js', 'mjs', 'cjs', 'jsx'], build: () => StreamLanguage.define(javascript) },
  { id: 'typescript', label: 'TypeScript', aliases: ['ts', 'tsx', 'mts', 'cts'], build: () => StreamLanguage.define(typescript) },
  { id: 'python', label: 'Python', aliases: ['py', 'python3'], build: () => StreamLanguage.define(python) },
  { id: 'rust', label: 'Rust', aliases: ['rs'], build: () => StreamLanguage.define(rust) },
  { id: 'json', label: 'JSON', aliases: ['jsonc', 'json5'], build: () => StreamLanguage.define(json) },
  { id: 'yaml', label: 'YAML', aliases: ['yml'], build: () => StreamLanguage.define(yaml) },
  { id: 'toml', label: 'TOML', aliases: [], build: () => StreamLanguage.define(toml) },
  { id: 'bash', label: 'Bash', aliases: ['sh', 'zsh', 'shell', 'console', 'fish'], build: () => StreamLanguage.define(shell) },
  { id: 'powershell', label: 'PowerShell', aliases: ['ps1', 'pwsh', 'posh'], build: () => StreamLanguage.define(powerShell) },
  { id: 'sql', label: 'SQL', aliases: ['sqlite', 'postgres', 'postgresql', 'mysql'], build: () => StreamLanguage.define(standardSQL) },
  { id: 'html', label: 'HTML', aliases: ['htm', 'html-live'], build: () => StreamLanguage.define(html) },
  { id: 'xml', label: 'XML', aliases: ['svg', 'xhtml', 'xsl'], build: () => StreamLanguage.define(xml) },
  { id: 'css', label: 'CSS', aliases: [], build: () => StreamLanguage.define(css) },
  { id: 'scss', label: 'SCSS', aliases: ['sass', 'less'], build: () => StreamLanguage.define(sCSS) },
  { id: 'go', label: 'Go', aliases: ['golang'], build: () => StreamLanguage.define(go) },
  { id: 'c', label: 'C', aliases: ['h'], build: () => StreamLanguage.define(c) },
  { id: 'cpp', label: 'C++', aliases: ['c++', 'cc', 'cxx', 'hpp', 'hh'], build: () => StreamLanguage.define(cpp) },
  { id: 'java', label: 'Java', aliases: [], build: () => StreamLanguage.define(java) },
  { id: 'csharp', label: 'C#', aliases: ['cs', 'c#'], build: () => StreamLanguage.define(csharp) },
  { id: 'ruby', label: 'Ruby', aliases: ['rb'], build: () => StreamLanguage.define(ruby) },
  { id: 'php', label: 'PHP', aliases: [], build: () => StreamLanguage.define(phpMode) },
  { id: 'swift', label: 'Swift', aliases: [], build: () => StreamLanguage.define(swift) },
  { id: 'kotlin', label: 'Kotlin', aliases: ['kt', 'kts'], build: () => StreamLanguage.define(kotlin) },
  { id: 'r', label: 'R', aliases: ['rscript'], build: () => StreamLanguage.define(r) },
  { id: 'lua', label: 'Lua', aliases: [], build: () => StreamLanguage.define(lua) },
  { id: 'markdown', label: 'Markdown', aliases: ['md', 'mdx'], build: () => commonmarkLanguage },
  { id: 'diff', label: 'Diff', aliases: ['patch'], build: () => StreamLanguage.define(diff) },
  { id: 'dockerfile', label: 'Dockerfile', aliases: ['docker'], build: () => StreamLanguage.define(dockerFile) },
  { id: 'ini', label: 'INI', aliases: ['conf', 'cfg', 'properties', 'env'], build: () => StreamLanguage.define(properties) },
  { id: 'graphql', label: 'GraphQL', aliases: ['gql'], build: () => StreamLanguage.define(graphqlMode) },
  { id: 'latex', label: 'LaTeX', aliases: ['tex', 'sty', 'cls', 'bib'], build: () => StreamLanguage.define(stex) },
];

const BY_TOKEN = new Map();
const CACHE = new Map();

for (const entry of CODE_LANGUAGES) {
  if (entry.id) BY_TOKEN.set(entry.id, entry);
  for (const alias of entry.aliases) BY_TOKEN.set(alias, entry);
}

/** First language token of a fenced code block info string (e.g. `python title="x"` -> `python`). */
export function extractLangToken(info) {
  const trimmed = String(info || '').trim();
  if (!trimmed) return '';
  return trimmed.split(/[\s{]/)[0].toLowerCase();
}

/** Find the registry entry for a fence language token, or `null` if unknown/plain. */
export function findCodeLanguageEntry(info) {
  const token = extractLangToken(info);
  if (!token) return null;
  return BY_TOKEN.get(token) || null;
}

/**
 * Resolver passed to `markdown({ extensions: [GFM], codeLanguages: resolveCodeLanguage })`.
 * Returns a cached CodeMirror `Language` or `null` for plain/unknown languages.
 */
export function resolveCodeLanguage(info) {
  const entry = findCodeLanguageEntry(info);
  if (!entry || !entry.build) return null;
  if (!CACHE.has(entry.id)) {
    CACHE.set(entry.id, entry.build());
  }
  return CACHE.get(entry.id);
}

/** Display label shown in the code block toolbar pill. */
export function languageLabel(info) {
  const token = extractLangToken(info);
  if (!token) return 'Plain text';
  const entry = BY_TOKEN.get(token);
  if (entry) return entry.label;
  return token;
}

/** Filter `CODE_LANGUAGES` by user search query (matches label, id, or aliases). */
export function filterCodeLanguages(query) {
  const q = String(query || '').trim().toLowerCase();
  if (!q) return CODE_LANGUAGES;
  return CODE_LANGUAGES.filter((entry) => {
    if (entry.label.toLowerCase().includes(q)) return true;
    if (entry.id && entry.id.includes(q)) return true;
    return entry.aliases.some((a) => a.includes(q));
  });
}

/** True when a language matches the given entry id or alias (for checkmark display). */
export function isCurrentLanguage(rawLang, entryId) {
  const token = extractLangToken(rawLang);
  if (!entryId) {
    if (!token) return true;
    const entry = BY_TOKEN.get(token);
    return Boolean(entry && entry.id === '');
  }
  if (!token) return false;
  const entry = BY_TOKEN.get(token);
  return entry ? entry.id === entryId : token === entryId;
}
