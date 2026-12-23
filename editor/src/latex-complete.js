/**
 * Suggestions in the LaTeX editor, using @codemirror/autocomplete:
 * commands after `\`, environments, labels, citations and packages inside `{…}`, and the `/` menu.
 */

import { EditorSelection, Prec } from '@codemirror/state';
import { EditorView, keymap } from '@codemirror/view';
import {
  acceptCompletion,
  autocompletion,
  closeCompletion,
  completionStatus,
  hasNextSnippetField,
  pickedCompletion,
  selectedCompletion,
  snippet,
  startCompletion,
} from '@codemirror/autocomplete';
import { ARGUMENTS, ENVIRONMENTS, INSERT_MENU, LATEX_COMMANDS } from './latex-commands.js';

/** Environments whose text TeX doesn't read as LaTeX. */
const VERBATIM = new Set([
  'verbatim', 'verbatim*', 'Verbatim', 'BVerbatim', 'LVerbatim', 'lstlisting', 'minted', 'comment', 'filecontents', 'filecontents*',
]);

/** Commands whose argument has its own suggestions: the list opens as soon as they are inserted. */
const OPENS_LIST = /^\\(?:begin|end|(?!href$|hyperref$)[a-zA-Z]*ref(?:range)?\*?|[a-zA-Z]*cite[a-z]*\*?|usepackage|RequirePackage|documentclass|bibliographystyle|pagestyle|pagenumbering|theoremstyle|(?:text|page)?color)$/;

/* ------------------------------------------------------------------ what the text defines */

const SECTION = /^(?:part|chapter|(?:sub){0,2}section|(?:sub)?paragraph)$/;
const DEFINES = /^(?:(?:re)?new|provide)command$|^DeclareRobustCommand$|^DeclareMathOperator$|^DeclarePairedDelimiter$|^(?:New|Renew|Provide|Declare)DocumentCommand$/;
const TOKEN = /%[^\n]*|\\(?:([a-zA-Z@]+)\*?|[^])/g;
const ARG = /\s*(?:\[[^\]\n]*\]\s*)?\{([^{}\n]*)\}/y;
const CITE_ARG = /\s*(?:\[[^\]\n]*\]\s*){0,2}\{([^{}]*)\}/y;
const NEW_NAME = /\s*(?:\{\s*(\\[a-zA-Z@]+)\s*\}|(\\[a-zA-Z@]+))\s*(?:\{([^{}\n]*)\}|\[(\d)\]\s*(\[)?)?/y;
const DEF_NAME = /\s*(\\[a-zA-Z@]+)((?:#\d)*)/y;

function plural(n) {
  return n ? `macro, ${n} argument${n > 1 ? 's' : ''}` : 'macro';
}

/**
 * One pass over the text: labels, citation keys, macros and environments, skipping comments and
 * verbatim text. `envs` are the `\begin` and `\end` in order, `verbatim` the ranges left out.
 */
function scan(text) {
  const out = { labels: [], bibitems: [], cites: [], macros: new Map(), newEnvs: new Map(), colors: [], envs: [], verbatim: [] };
  const open = [];
  let section = '';
  const read = (re, at) => {
    re.lastIndex = at;
    return re.exec(text);
  };
  TOKEN.lastIndex = 0;
  let m;
  while ((m = TOKEN.exec(text)) !== null) {
    const name = m[1];
    if (!name) continue;
    const after = TOKEN.lastIndex;
    if (name === 'begin' || name === 'end') {
      const arg = read(ARG, after);
      if (!arg) continue;
      const env = arg[1].trim();
      const to = ARG.lastIndex;
      out.envs.push({ begin: name === 'begin', name: env, from: m.index, to, nameFrom: to - 1 - arg[1].length });
      if (name === 'end') {
        const i = open.lastIndexOf(env);
        if (i >= 0) open.length = i;
      } else if (VERBATIM.has(env)) {
        const end = text.indexOf(`\\end{${env}}`, to);
        out.verbatim.push({ from: to, to: end < 0 ? text.length + 1 : end, closed: end >= 0 });
        if (end < 0) break;
        TOKEN.lastIndex = end;
      } else {
        open.push(env);
      }
      if (TOKEN.lastIndex < to) TOKEN.lastIndex = to;
    } else if (name === 'verb' || name === 'lstinline') {
      let at = after;
      if (name === 'lstinline' && text[at] === '[') at = text.indexOf(']', at) + 1 || at;
      const close = text[at] === '{' ? '}' : text[at];
      const end = text.indexOf(close, at + 1);
      const eol = text.indexOf('\n', at);
      if (end > 0 && (eol < 0 || end < eol)) TOKEN.lastIndex = end + 1;
    } else if (name === 'label' || name === 'bibitem' || name === 'definecolor' || name === 'colorlet') {
      const arg = read(ARG, after);
      if (!arg || !arg[1].trim()) continue;
      const key = arg[1].trim();
      if (name === 'label') {
        const env = open.length && open[open.length - 1] !== 'document' ? open[open.length - 1] : '';
        out.labels.push({ key, detail: env || section });
      } else if (name === 'bibitem') {
        const entry = text.slice(ARG.lastIndex, ARG.lastIndex + 60).split(/\n\s*\n|\\bibitem|\\end/)[0];
        out.bibitems.push({ key, detail: entry.replace(/\s+/g, ' ').trim() });
      } else {
        out.colors.push(key);
      }
    } else if (/cite/.test(name) && name !== 'setcitestyle') {
      const arg = read(CITE_ARG, after);
      if (arg) out.cites.push({ keys: arg[1], from: m.index, to: CITE_ARG.lastIndex });
    } else if (SECTION.test(name)) {
      const arg = read(ARG, after);
      if (arg) section = arg[1].trim();
    } else if (DEFINES.test(name)) {
      const def = read(NEW_NAME, after);
      if (!def) continue;
      const operator = name === 'DeclareMathOperator';
      let args = 0;
      if (/Document/.test(name)) args = (def[3] || '').replace(/[^mr]/g, '').length;
      else if (name === 'DeclarePairedDelimiter') args = 1;
      else if (def[4]) args = Number(def[4]) - (def[5] ? 1 : 0);
      out.macros.set(def[1] || def[2], { args, detail: operator ? `operator ${def[3] || ''}`.trim() : plural(args) });
      TOKEN.lastIndex = Math.max(after, NEW_NAME.lastIndex - (def[3] || '').length);
    } else if (/^(?:[egx]?def|let)$/.test(name)) {
      const def = read(DEF_NAME, after);
      if (!def) continue;
      const args = def[2].length / 2;
      out.macros.set(def[1], { args, detail: plural(args) });
      TOKEN.lastIndex = DEF_NAME.lastIndex;
    } else if (/^(?:(?:re)?newenvironment|newtheorem|(?:New|Renew|Provide|Declare)DocumentEnvironment|newtcolorbox|newtcbtheorem)$/.test(name)) {
      const arg = read(ARG, after);
      if (arg && arg[1].trim()) out.newEnvs.set(arg[1].trim(), name === 'newtheorem' ? 'theorem kind' : 'own environment');
    }
  }
  return out;
}

const scans = new WeakMap(); // Text -> scan(text)

function scanOf(doc) {
  let known = scans.get(doc);
  if (!known) scans.set(doc, (known = scan(doc.toString())));
  return known;
}

/** Is `pos` in a comment or in `\verb|…|`, as far as its line tells? */
function skipsLine(before) {
  for (let i = 0; i < before.length; i++) {
    if (before[i] === '%') return true;
    if (before[i] !== '\\') continue;
    const verb = /^\\(?:verb\*?|lstinline(?:\[[^\]]*\])?)([^a-zA-Z\s*])/.exec(before.slice(i, i + 200));
    if (!verb) {
      i++;
      continue;
    }
    const end = before.indexOf(verb[1] === '{' ? '}' : verb[1], i + verb[0].length);
    if (end < 0) return true;
    i = end;
  }
  return false;
}

function verbatimAt(doc, pos) {
  return scanOf(doc).verbatim.find((v) => pos >= v.from && pos < v.to) || null;
}

/** Environments that are open at `pos`, the innermost first. */
function openEnvs(doc, pos) {
  const open = [];
  for (const e of scanOf(doc).envs) {
    if (e.from >= pos) break;
    if (e.begin) {
      if (e.name) open.push(e.name);
    } else {
      const i = open.lastIndexOf(e.name);
      if (i >= 0) open.length = i;
    }
  }
  return open.reverse();
}

/** The `\end` that belongs to a `\begin` at `from` and has no other `\begin` of its name, or null. */
function strayEnd(doc, from) {
  const { envs } = scanOf(doc);
  let depth = 0;
  for (const e of envs) {
    if (e.from <= from) continue;
    if (e.begin) depth++;
    else if (depth-- === 0) {
      const same = envs.filter((o) => o.name === e.name && o.from !== from);
      const begins = same.filter((o) => o.begin).length;
      return same.length - begins > begins ? e : null;
    }
  }
  return null;
}

/* ------------------------------------------------------------------ inserting */

function insertText(view, completion, from, to, insert, cursor = insert.length) {
  view.dispatch({
    changes: { from, to, insert },
    selection: { anchor: from + cursor },
    scrollIntoView: true,
    userEvent: 'input.complete',
    annotations: pickedCompletion.of(completion),
  });
}

function insertCommand(template, label, text) {
  const fill = template && snippet(template);
  return (view, completion, from, to) => {
    const next = view.state.sliceDoc(to, to + 1);
    // The arguments are there already when a command's name is changed.
    if (!fill || next === '{' || next === '[') {
      insertText(view, completion, from, to, fill ? label : text);
      return;
    }
    fill(view, completion, from, to);
    if (OPENS_LIST.test(label)) startCompletion(view);
  };
}

function envTemplate([name, , args = '', body = '\t${}']) {
  return { head: `\\begin{${name}}${args}`, tail: `\n${body}\n\\end{${name}}` };
}

/** Insert a whole environment for the `\begin…` in [from, to), using an `\end` that is there. */
function insertEnvironment(env) {
  const { head, tail } = envTemplate(env);
  const whole = snippet(head + tail);
  const start = snippet(`${head}\${}`);
  return (view, completion, from, to) => {
    // Only a `\begin{…}` that is being changed takes an `\end` of another name with it.
    const changed = view.state.sliceDoc(from, from + 7) === '\\begin{';
    const end = strayEnd(view.state.doc, from);
    if (!end || (end.name !== env[0] && !changed)) {
      whole(view, completion, from, to);
      return;
    }
    if (end.name !== env[0]) {
      view.dispatch({ changes: { from: end.nameFrom, to: end.to - 1, insert: env[0] }, userEvent: 'input.complete' });
    }
    start(view, completion, from, to);
  };
}

/* ------------------------------------------------------------------ after a backslash */

const envOption = (env, label) => ({
  label,
  detail: env[1],
  type: 'class',
  boost: env[4] || 0,
  apply: insertEnvironment(env),
});

const COMMAND_OPTIONS = LATEX_COMMANDS.map((c) => ({
  label: c.label,
  detail: c.detail,
  type: c.type,
  boost: c.boost,
  plain: !c.template && !/\s$/.test(c.text),
  apply: insertCommand(c.template, c.label, c.text),
}));
COMMAND_OPTIONS.push(
  { label: '\\begin', detail: '{} environment', type: 'class', boost: 60, apply: insertCommand('\\begin{${}}', '\\begin') },
  { label: '\\end', detail: '{} end of an environment', type: 'class', boost: -50, apply: insertCommand('\\end{${}}', '\\end') }
);
const NAMES = new Set(COMMAND_OPTIONS.map((o) => o.label));
// `\figure` and the like stand for the whole environment, unless there is such a command.
// They come after commands: `\alpha` before `\align`.
COMMAND_OPTIONS.push(...ENVIRONMENTS.filter(([name]) => !NAMES.has(`\\${name}`)).map((env) => ({ ...envOption(env, `\\${env[0]}`), boost: (env[4] || 0) - 40 })));

const BEGIN_OPTIONS = ENVIRONMENTS.map((env) => ({ ...envOption(env, `\\begin{${env[0]}}`), boost: (env[4] || 0) - 60 }));
const ENV_OPTIONS = ENVIRONMENTS.map((env) => envOption(env, env[0]));
const ENV_NAMES = new Set(ENVIRONMENTS.map((env) => env[0]));

const COMMAND = /^\\[a-zA-Z@]*\*?$/;
/** A name that is being defined is the user's own. */
const DEFINING = /\\(?:(?:new|provide)command|DeclareRobustCommand|DeclareMathOperator|DeclarePairedDelimiter|(?:New|Provide|Declare)DocumentCommand)\*?\s*\{?$|\\[egx]?def\s*$|\\let\s*$/;
const REDEFINING = /\\(?:renewcommand|RenewDocumentCommand)\*?\s*\{?$/;

function commandResult(doc, from, pos, before) {
  const { macros } = scanOf(doc);
  const own = [...macros].map(([label, { args, detail }]) => ({
    label,
    detail,
    type: 'variable',
    boost: 40,
    plain: !args,
    apply: insertCommand(args ? `${label}${'{${}}'.repeat(args)}\${}` : null, label, label),
  }));
  let options = macros.size ? COMMAND_OPTIONS.filter((o) => !macros.has(o.label)) : COMMAND_OPTIONS;
  options = options.concat(own);
  if (REDEFINING.test(before)) {
    options = options
      .filter((o) => o.type !== 'class' && COMMAND.test(o.label))
      .map((o) => ({ ...o, apply: (view, c, a, b) => insertText(view, c, a, b, o.label) }));
    return { from, options, validFor: COMMAND };
  }
  const env = openEnvs(doc, from)[0];
  if (env) {
    options.push({
      label: `\\end{${env}}`,
      detail: 'close the environment',
      type: 'class',
      boost: 70,
      apply: (view, c, a, b) => {
        const old = /^\{[^{}\n]*\}/.exec(view.state.sliceDoc(b, b + 80));
        insertText(view, c, a, b + (old ? old[0].length : 0), `\\end{${env}}`);
      },
    });
  }
  // Whole environments are listed twice, as `\figure` and `\begin{figure}`: show the second only for `\b…`.
  const isBegin = (text) => /^\\be?g?i?n?$/.test(text);
  const begin = isBegin(doc.sliceString(from, pos));
  return {
    from,
    options: begin ? options.concat(BEGIN_OPTIONS) : options,
    validFor: (text) => COMMAND.test(text) && isBegin(text) === begin,
  };
}

/* ------------------------------------------------------------------ inside an argument */

/** Pick a value of the argument at the cursor. `several`: more may follow after a comma. */
function insertValue(value, several) {
  return (view, completion, from, to) => {
    const line = view.state.doc.lineAt(to);
    const rest = line.text.slice(to - line.from);
    if (several) {
      const closed = /^[^{}]*\}/.test(rest);
      insertText(view, completion, from, to, closed ? value : `${value}}`, value.length);
      return;
    }
    const old = /^[^{}\s\\]*\}/.exec(rest);
    insertText(view, completion, from, to + (old ? old[0].length : 0), `${value}}`);
  };
}

function valueOptions(values, several) {
  return values.map((v, i) => ({
    ...v,
    sortText: String(i).padStart(6, '0'),
    apply: insertValue(v.label, several),
  }));
}

function uniqueByLabel(list) {
  const seen = new Set();
  return list.filter((v) => v.label && !seen.has(v.label) && seen.add(v.label));
}

function endOfBegin(state, pos) {
  const rest = state.sliceDoc(pos, state.doc.lineAt(pos).to);
  const old = /^[a-zA-Z*]*\}/.exec(rest);
  return pos + (old ? old[0].length : 0);
}

function argumentResult(state, pos, command, inner) {
  const { doc } = state;
  const name = command.name.replace(/\*$/, '');
  const from = pos - inner.length;

  if (name === 'begin') {
    const { newEnvs, envs } = scanOf(doc);
    const own = new Map(newEnvs);
    for (const e of envs) {
      if (e.from !== command.from && !own.has(e.name) && !ENV_NAMES.has(e.name)) own.set(e.name, 'used in this text');
    }
    own.delete('');
    const replaceBegin = (o) => ({
      ...o,
      apply: (view, c) => o.apply(view, c, command.from, endOfBegin(view.state, view.state.selection.main.head)),
    });
    const mine = [...own].map(([env, detail]) => ({ ...envOption([env, detail], env), boost: 30 }));
    return {
      from,
      options: ENV_OPTIONS.filter((o) => !own.has(o.label)).concat(mine).map(replaceBegin),
      validFor: /^[a-zA-Z*]*$/,
    };
  }
  if (name === 'end') {
    const names = [...new Set(openEnvs(doc, command.from))];
    const options = names.map((env, i) => ({
      label: env,
      detail: i ? 'open further out' : 'open here',
      type: 'class',
      boost: Math.max(0, 90 - i * 10),
      apply: insertValue(env, false),
    }));
    return options.length ? { from, options, validFor: /^[a-zA-Z*]*$/ } : null;
  }

  const last = inner.slice(inner.lastIndexOf(',') + 1);
  const partFrom = pos - last.trimStart().length;
  const result = (values, several) => {
    // Values that are in this argument already are not offered again.
    const used = several ? new Set(inner.split(',').slice(0, -1).map((k) => k.trim())) : new Set();
    const list = uniqueByLabel(values).filter((v) => !used.has(v.label));
    return list.length
      ? { from: several ? partFrom : from, options: valueOptions(list, several), validFor: several ? /^[^{}\\%,]*$/ : /^[^{}\\%]*$/ }
      : null;
  };

  if (/ref$|refrange$/.test(name) && name !== 'href' && name !== 'hyperref') {
    const labels = scanOf(doc).labels.map((l) => ({ label: l.key, detail: l.detail, type: 'variable' }));
    return result(labels, /^(?:label)?[cC]ref$|^cpageref$/.test(name));
  }
  if (/cite/.test(name) && name !== 'setcitestyle') {
    const { bibitems, cites } = scanOf(doc);
    const values = bibitems.map((b) => ({ label: b.key, detail: b.detail, type: 'text' }));
    for (const c of cites) {
      if (pos > c.from && pos <= c.to) continue;
      for (const key of c.keys.split(',')) {
        if (key.trim() !== '*') values.push({ label: key.trim(), detail: 'cited in this text', type: 'text' });
      }
    }
    return result(values, true);
  }
  if (name === 'usepackage' || name === 'RequirePackage') return result(ARGUMENTS.usepackage, true);
  if (/^(?:text|page|cell|row|column|f?)color(?:box)?$/.test(name)) {
    const own = scanOf(doc).colors.map((label) => ({ label, detail: 'own colour', type: 'namespace' }));
    return result(own.concat(ARGUMENTS.color), false);
  }
  const fixed = name === 'thispagestyle' ? ARGUMENTS.pagestyle : Object.prototype.hasOwnProperty.call(ARGUMENTS, name) && ARGUMENTS[name];
  return fixed ? result(fixed, false) : null;
}

/** The command whose first `{…}` the cursor is in, from the text before it. */
const IN_ARGUMENT = /\\([a-zA-Z@]+\*?)\s*(?:\[[^\]]*\]\s*){0,2}\{([^{}\\%]*)$/;
const IN_RANGE = /\\([cC]refrange\*?)\s*\{[^{}]*\}\s*\{([^{}\\%]*)$/;
const IN_HYPERREF = /\\hyperref\[([^\]{}\\%]*)$/;

/* ------------------------------------------------------------------ the `/` menu */

const MENU = INSERT_MENU.map(([label, detail, keywords, body], i) => {
  const env = body.startsWith('env:') ? ENVIRONMENTS.find((e) => e[0] === body.slice(4)) : null;
  const parts = env && envTemplate(env);
  const fill = snippet(parts ? parts.head + parts.tail : body);
  return {
    label,
    detail,
    keywords: `${label} ${detail} ${keywords}`.toLowerCase(),
    type: 'keyword',
    boost: 99 - i,
    apply(view, completion, from, to) {
      fill(view, completion, from, to);
      if (OPENS_LIST.test(detail)) startCompletion(view);
    },
  };
});

/** Suggestions for `/query` before the cursor; the rules of Markdown's menu (slash-menu.js), except that
 * a number after the slash is a division. */
function slashMatch(before) {
  const match = /(?:^|\s)\/((?:[a-zA-Z][a-zA-Z0-9_-]*)?)$/.exec(before);
  if (!match) return null;
  // `$a /b$` is a division.
  const dollars = before.replace(/\\[^]/g, '').split('$').length - 1;
  if (dollars % 2) return null;
  const query = match[1].toLowerCase();
  const options = MENU.filter((item) => item.keywords.includes(query));
  return options.length ? { length: match[1].length + 1, options } : null;
}

function slashResult(from, options) {
  return {
    from,
    options,
    filter: false,
    // Narrows the list while typing, without looking at the whole text again.
    update(_result, start, _to, context) {
      const line = context.state.doc.lineAt(context.pos);
      const match = slashMatch(line.text.slice(0, context.pos - line.from));
      return match && context.pos - match.length === start ? slashResult(start, match.options) : null;
    },
  };
}

/* ------------------------------------------------------------------ the source */

export function latexCompletionSource(context) {
  const { state, pos } = context;
  if (state.readOnly) return null;
  const line = state.doc.lineAt(pos);
  const before = line.text.slice(0, pos - line.from);

  // First what the line alone tells: this runs on every key.
  const slash = slashMatch(before);
  const command = /(\\+)([a-zA-Z@]*\*?)$/.exec(before);
  const named = command && command[1].length % 2 === 1;
  const near = before.slice(-2000);
  const argument = slash || command ? null : IN_ARGUMENT.exec(near) || IN_RANGE.exec(near);
  const hyperref = slash || command || argument ? null : IN_HYPERREF.exec(near);
  if (!slash && !named && !argument && !hyperref) return null;
  if (skipsLine(before)) return null;

  const verbatim = verbatimAt(state.doc, pos);
  if (verbatim) {
    // Only the way out of one that was just begun.
    if (verbatim.closed || !argument || argument[1] !== 'end') return null;
  }
  if (slash) return slashResult(pos - slash.length, slash.options);
  if (named) {
    const from = pos - command[2].length - 1;
    const text = line.text.slice(0, from - line.from);
    return DEFINING.test(text) ? null : commandResult(state.doc, from, pos, text);
  }
  if (argument) {
    const from = pos - (near.length - argument.index);
    let slashes = 0;
    while (line.text[from - line.from - 1 - slashes] === '\\') slashes++;
    return slashes % 2 ? null : argumentResult(state, pos, { name: argument[1], from }, argument[2]);
  }
  const labels = scanOf(state.doc).labels.map((l) => ({ label: l.key, detail: l.detail, type: 'variable' }));
  const options = uniqueByLabel(labels).map((l) => ({ ...l, apply: l.label }));
  return options.length ? { from: pos - hyperref[1].length, options, validFor: /^[^\]{}\\%]*$/ } : null;
}

/* ------------------------------------------------------------------ keys */

/** Is what stands before the cursor already the whole of the selected command? */
function isTyped(state) {
  const option = selectedCompletion(state);
  if (!option || !option.plain) return false;
  const pos = state.selection.main.head;
  const text = state.sliceDoc(Math.max(0, pos - option.label.length - 1), pos);
  return text.endsWith(option.label) && text !== `\\${option.label}`;
}

/** Enter after a command typed to its end is a line break. */
function enter(view) {
  if (completionStatus(view.state) !== 'active' || !isTyped(view.state)) return false;
  closeCompletion(view);
  return false;
}

/** Tab accepts, but goes on to the next place of a snippet when there is nothing left to complete. */
function tab(view) {
  if (completionStatus(view.state) !== 'active') return false;
  if (isTyped(view.state)) {
    closeCompletion(view);
    return !hasNextSnippetField(view.state);
  }
  return acceptCompletion(view);
}

/** Has the line as many opening as closing braces (or brackets)? */
function isBalanced(text, open, close) {
  let depth = 0;
  for (let i = 0; i < text.length; i++) {
    if (text[i] === '\\') i++;
    else if (text[i] === '%') break;
    else if (text[i] === open) depth++;
    else if (text[i] === close) depth--;
  }
  return depth === 0;
}

/** Typing a brace that a suggestion has inserted steps over it, as with an auto-closed one. */
const typeOver = EditorView.inputHandler.of((view, from, to, insert) => {
  if (from !== to || view.state.readOnly || view.state.selection.ranges.length > 1 || !/^[{}\]]$/.test(insert)) return false;
  const around = view.state.sliceDoc(Math.max(0, from - 1), from + 1);
  if (around.length < 2 || around[1] !== insert || around[0] === '\\') return false;
  if (insert === '{' && !/[}\]]/.test(around[0])) return false;
  const { text } = view.state.doc.lineAt(from);
  if (!(insert === ']' ? isBalanced(text, '[', ']') : isBalanced(text, '{', '}'))) return false;
  view.dispatch({ selection: EditorSelection.cursor(from + 1), scrollIntoView: true, userEvent: 'input.type' });
  return true;
});

/** Autocomplete for LaTeX mode. */
export function latexCompletion() {
  return [
    // Before the keys of autocompletion() and of snippets.
    Prec.highest(keymap.of([{ key: 'Enter', run: enter }, { key: 'Tab', run: tab }])),
    typeOver,
    autocompletion({
      override: [latexCompletionSource],
      activateOnTyping: true,
      activateOnTypingDelay: 10,
      closeOnBlur: true,
    }),
  ];
}
