/**
 * Set in an editor whose document is only a piece of a note (the text of a column or a tab),
 * which has no front matter and no title of its own.
 */

import { Facet, StateEffect, StateField } from '@codemirror/state';

export const fragmentFacet = Facet.define({ combine: (values) => values.some(Boolean) });

/** Whether the editor of a fragment got or lost the focus. */
export const setPaneFocus = StateEffect.define();
/**
 * In the editor of a fragment: true while it is not written in. Its cursor then stands nowhere,
 * so a diagram or widget at that place is drawn and not shown as its source.
 */
export const paneIdle = StateField.define({
  create: () => true,
  update(value, tr) {
    for (const e of tr.effects) if (e.is(setPaneFocus)) return !e.value;
    return value;
  },
});
