# NoteDeck themes

Settings → **Import theme…** loads a JSON file like the examples in this folder. `example.json` has every key; the app
shows it under **What the JSON file looks like** and can save a copy of it. The theme is
copied into the app config, so the file can be moved or deleted afterwards. Importing a file
whose `name` matches an existing custom theme replaces that theme.

```json
{
  "name": "Paper",
  "base": "light",
  "colors": { "bg": "#f7f4ee", "text": "#1f1b16", "accent": "#8a4b2a" },
  "fonts": { "ui": "IBM Plex Sans, sans-serif", "mono": "IBM Plex Mono, monospace" },
  "radius": 6
}
```

| Key | Meaning |
| --- | --- |
| `name` | Required, up to 48 characters |
| `base` | `"light"` or `"dark"` (default `"dark"`): the built-in palette the overrides sit on, and the mode used for PDFs, code highlighting and Markdown |
| `colors` | Any of the keys below; leave a key out to keep the base value |
| `fonts.ui`, `fonts.mono` | Comma-separated family names (letters, digits, spaces, `-`, `_`). Fonts must be installed; nothing is downloaded |
| `radius` | Base corner radius in px, 0–16 (default 8). Small and large radii follow from it |

Colour keys: `bg` (page), `sidebar` (sidebar, top bar, status bar), `surface` (menus, dialogs,
inputs), `sunken` (PDF and slide backdrop, code), `hover`, `active`, `selected`, `text`,
`textMuted`, `textFaint`, `border`, `borderStrong`, `accent` (primary button, focus),
`accentText` (text on the accent), `accentSoft`, `danger`, `warn`, `ok`, `highlight`,
`highlightText`, `highlightActive` (search hits).

Colours are `#rgb`, `#rgba`, `#rrggbb`, `#rrggbbaa`, `rgb()`, `rgba()`, `hsl()`, `hsla()` or a colour
keyword (`transparent`, `black`, `white` and a few basic names). Anything else, like `url()` or `var()`, rejects the file. Unknown keys are ignored.

The editor font size stays in Settings; a theme doesn't change it.
