//! Custom UI themes loaded from a JSON file the user picks.
//!
//! A theme is a base (`light` or `dark`) plus overrides for a fixed set of colour tokens,
//! the UI and mono font families and the corner radius. Everything is validated here, so
//! the UI can apply the stored values with `style.setProperty` without further checks.
//! Unknown keys are ignored; a bad value rejects the whole file with a message saying which.
//!
//! ```json
//! {
//!   "name": "Sepia",
//!   "base": "light",
//!   "colors": { "bg": "#f6f1e7", "sidebar": "#efe8da", "text": "#2b2520", "accent": "#8a4b2a" },
//!   "fonts": { "ui": "IBM Plex Sans", "mono": "IBM Plex Mono" },
//!   "radius": 8
//! }
//! ```

use std::collections::BTreeMap;

pub use notedeck_types::CustomTheme;
use serde_json::Value;

/// Largest theme file accepted.
pub const MAX_THEME_BYTES: u64 = 64 * 1024;
/// Most custom themes kept in the config.
pub const MAX_THEMES: usize = 32;

/// JSON colour key -> CSS custom property set on the app root.
pub const COLOR_KEYS: &[(&str, &str)] = &[
    ("bg", "--bg"),
    ("sidebar", "--bg-side"),
    ("surface", "--bg-elev"),
    ("sunken", "--bg-sunken"),
    ("hover", "--bg-hover"),
    ("active", "--bg-active"),
    ("selected", "--bg-selected"),
    ("text", "--fg"),
    ("textMuted", "--fg-muted"),
    ("textFaint", "--fg-faint"),
    ("border", "--border"),
    ("borderStrong", "--border-strong"),
    ("accent", "--accent"),
    ("accentText", "--accent-fg"),
    ("accentSoft", "--accent-soft"),
    ("danger", "--danger"),
    ("warn", "--warn"),
    ("ok", "--ok"),
    ("highlight", "--mark"),
    ("highlightText", "--mark-fg"),
    ("highlightActive", "--mark-active"),
];

/// Parse and validate a theme file. `existing` are the ids already in use.
pub fn parse_theme(json: &str, existing: &[String]) -> Result<CustomTheme, String> {
    if json.len() as u64 > MAX_THEME_BYTES {
        return Err("Theme file is larger than 64 KB".into());
    }
    let v: Value = serde_json::from_str(json).map_err(|e| format!("Not valid JSON: {e}"))?;
    let obj = v.as_object().ok_or("A theme file must be a JSON object")?;

    let name = obj
        .get("name")
        .and_then(Value::as_str)
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .ok_or("The theme needs a \"name\"")?;
    if name.chars().count() > 48 || name.chars().any(char::is_control) {
        return Err("\"name\" must be at most 48 characters".into());
    }

    let base = match obj.get("base") {
        None | Some(Value::Null) => "dark",
        Some(b) => match b.as_str() {
            Some("light") => "light",
            Some("dark") => "dark",
            _ => return Err(format!("\"base\" must be \"light\" or \"dark\", not {b}")),
        },
    };

    let mut colors = BTreeMap::new();
    if let Some(c) = obj.get("colors") {
        let c = c.as_object().ok_or("\"colors\" must be an object")?;
        for (key, val) in c {
            let Some((_, var)) = COLOR_KEYS.iter().find(|(k, _)| k == key) else { continue };
            let s = val.as_str().ok_or_else(|| format!("colors.{key} must be a colour in quotes, not {val}"))?;
            let s = valid_color(s).ok_or_else(|| format!("colors.{key}: \"{s}\" is not a colour. Use a form like \"#8a4b2a\""))?;
            colors.insert((*var).to_string(), s);
        }
    }

    let (mut font_ui, mut font_mono) = (None, None);
    if let Some(f) = obj.get("fonts") {
        let f = f.as_object().ok_or("\"fonts\" must be an object")?;
        for (key, slot) in [("ui", &mut font_ui), ("mono", &mut font_mono)] {
            if let Some(val) = f.get(key) {
                let s = val.as_str().ok_or_else(|| format!("fonts.{key} must be font names in quotes, not {val}"))?;
                *slot = Some(font_family(s).ok_or_else(|| format!("fonts.{key}: \"{s}\" is not a font family list"))?);
            }
        }
    }

    let radius = match obj.get("radius") {
        None | Some(Value::Null) => None,
        Some(r) => {
            let n = r.as_f64().ok_or_else(|| format!("\"radius\" must be a number without quotes, not {r}"))?;
            if !(0.0..=16.0).contains(&n) {
                return Err(format!("\"radius\" must be between 0 and 16, not {r}"));
            }
            Some(n.round() as u32)
        }
    };

    Ok(CustomTheme {
        id: unique_id(name, existing),
        name: name.to_string(),
        base: base.into(),
        colors,
        font_ui,
        font_mono,
        radius,
    })
}

/// Accept `#rgb`, `#rgba`, `#rrggbb`, `#rrggbbaa`, `rgb()/rgba()/hsl()/hsla()` with plain
/// numbers, or a CSS colour keyword. Returns the normalised (trimmed, lower-case) value.
fn valid_color(s: &str) -> Option<String> {
    let s = s.trim().to_ascii_lowercase();
    if s.len() > 64 {
        return None;
    }
    if let Some(hex) = s.strip_prefix('#') {
        let ok = matches!(hex.len(), 3 | 4 | 6 | 8) && hex.chars().all(|c| c.is_ascii_hexdigit());
        return ok.then_some(s);
    }
    for f in ["rgba(", "rgb(", "hsla(", "hsl("] {
        if let Some(inner) = s.strip_prefix(f) {
            let inner = inner.strip_suffix(')')?;
            let numbers = inner.split(|c: char| matches!(c, ' ' | ',' | '/')).filter(|p| !p.is_empty()).count();
            if numbers < 3 {
                return None;
            }
            let plain = inner.chars().any(|c| c.is_ascii_digit())
                && inner.chars().all(|c| c.is_ascii_digit() || matches!(c, ' ' | ',' | '.' | '%' | '/' | '-'));
            let ok = plain || is_hsl_with_deg(f, inner);
            return ok.then_some(s);
        }
    }
    const KEYWORDS: &[&str] = &["transparent", "black", "white", "gray", "grey", "silver", "red", "maroon", "orange",
        "gold", "yellow", "green", "olive", "teal", "navy", "blue", "purple", "brown", "tan", "beige", "ivory", "linen", "wheat"];
    KEYWORDS.contains(&s.as_str()).then_some(s)
}

/// `hsl(210deg 20% 30%)` style hue units.
fn is_hsl_with_deg(func: &str, inner: &str) -> bool {
    func.starts_with("hsl")
        && inner.contains("deg")
        && inner.chars().any(|c| c.is_ascii_digit())
        && inner
            .replace("deg", "")
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, ' ' | ',' | '.' | '%' | '/' | '-'))
}

/// Turn `IBM Plex Sans, "Noto Sans", sans-serif` into a safe, quoted `font-family` list.
/// Family names may contain letters, digits, spaces, `-` and `_` only.
fn font_family(s: &str) -> Option<String> {
    const GENERIC: &[&str] = &["serif", "sans-serif", "monospace", "system-ui", "ui-monospace", "ui-sans-serif", "ui-serif"];
    if s.len() > 200 {
        return None;
    }
    let mut out = Vec::new();
    for part in s.split(',') {
        let name = part.trim().trim_matches(|c| c == '"' || c == '\'').trim();
        if name.is_empty() {
            continue;
        }
        if !name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '-' | '_')) {
            return None;
        }
        if GENERIC.contains(&name) {
            out.push(name.to_string());
        } else {
            out.push(format!("\"{name}\""));
        }
    }
    (!out.is_empty() && out.len() <= 8).then(|| out.join(", "))
}

fn unique_id(name: &str, existing: &[String]) -> String {
    let mut slug: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' })
        .collect::<String>()
        .split('-')
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    if slug.is_empty() {
        slug = "theme".into();
    }
    if !existing.iter().any(|e| e == &slug) {
        return slug;
    }
    (2..).map(|n| format!("{slug}-{n}")).find(|c| !existing.iter().any(|e| e == c)).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_full_theme() {
        let t = parse_theme(
            r##"{"name":"Sepia Night","base":"dark","colors":{"bg":"#1A1714","text":"rgb(240, 230, 214)","accent":"hsl(28deg 60% 55%)","nope":"#fff"},
                "fonts":{"ui":"IBM Plex Sans, sans-serif","mono":"'JetBrains Mono'"},"radius":8.4}"##,
            &[],
        )
        .unwrap();
        assert_eq!(t.id, "sepia-night");
        assert_eq!(t.base, "dark");
        assert_eq!(t.colors.get("--bg").unwrap(), "#1a1714");
        assert_eq!(t.colors.get("--fg").unwrap(), "rgb(240, 230, 214)");
        assert!(t.colors.contains_key("--accent"));
        assert_eq!(t.colors.len(), 3, "unknown keys are dropped");
        assert_eq!(t.font_ui.as_deref(), Some("\"IBM Plex Sans\", sans-serif"));
        assert_eq!(t.font_mono.as_deref(), Some("\"JetBrains Mono\""));
        assert_eq!(t.radius, Some(8));
    }

    #[test]
    fn defaults_and_unique_ids() {
        let t = parse_theme(r#"{"name":"Ink"}"#, &["ink".into(), "ink-2".into()]).unwrap();
        assert_eq!(t.id, "ink-3");
        assert_eq!(t.base, "dark");
        assert!(t.colors.is_empty() && t.font_ui.is_none() && t.radius.is_none());
    }

    #[test]
    fn rejects_hostile_values() {
        let bad = [
            r#"{"name":"x","colors":{"bg":"red; background:url(http://e.vil)"}}"#,
            r#"{"name":"x","colors":{"bg":"url(http://e.vil/a.png)"}}"#,
            r#"{"name":"x","colors":{"bg":"rgb(1,2,3);x"}}"#,
            r#"{"name":"x","colors":{"bg":"var(--fg)"}}"#,
            r##"{"name":"x","colors":{"bg":"#12345"}}"##,
            r#"{"name":"x","colors":{"bg":"expression(alert(1))"}}"#,
            r#"{"name":"x","fonts":{"ui":"Inter\"; } body { display:none"}}"#,
            r#"{"name":"x","fonts":{"ui":"url(x)"}}"#,
            r#"{"name":"x","radius":40}"#,
            r#"{"name":"x","base":"blue"}"#,
            r#"{"colors":{}}"#,
            r#"[1,2]"#,
            "not json",
        ];
        for b in bad {
            assert!(parse_theme(b, &[]).is_err(), "should reject {b}");
        }
        let huge = format!(r#"{{"name":"x","pad":"{}"}}"#, "a".repeat(70_000));
        assert!(parse_theme(&huge, &[]).is_err());
    }

    /// The sample shown in Settings, saved from there and copied into the user guide.
    #[test]
    fn example_file_is_complete() {
        let json = include_str!("../../themes/example.json");
        let t = parse_theme(json, &[]).unwrap();
        let raw: Value = serde_json::from_str(json).unwrap();
        let mut keys: Vec<&str> = raw["colors"].as_object().unwrap().keys().map(String::as_str).collect();
        let mut all: Vec<&str> = COLOR_KEYS.iter().map(|(k, _)| *k).collect();
        keys.sort_unstable();
        all.sort_unstable();
        assert_eq!(keys, all);
        assert!(t.font_ui.is_some() && t.font_mono.is_some() && t.radius.is_some());
        let guide = include_str!("../../docs/USER_GUIDE.md").replace("\r\n", "\n");
        assert!(guide.contains(&json.replace("\r\n", "\n")), "the sample in docs/USER_GUIDE.md differs from themes/example.json");
    }

    #[test]
    fn errors_name_the_key() {
        for (json, part) in [
            (r#"{"name":"x","base":5}"#, "\"base\""),
            (r#"{"name":"x","colors":{"bg":5}}"#, "colors.bg"),
            (r#"{"name":"x","colors":{"text":"banana"}}"#, "colors.text: \"banana\""),
            (r#"{"name":"x","fonts":{"mono":1}}"#, "fonts.mono"),
            (r#"{"name":"x","radius":"8"}"#, "\"radius\""),
            (r#"{"name":"x","radius":40}"#, "not 40"),
        ] {
            let e = parse_theme(json, &[]).unwrap_err();
            assert!(e.contains(part), "{e}");
        }
    }

    #[test]
    fn colour_forms() {
        for ok in ["#fff", "#ffff", "#a1b2c3", "#a1b2c3d4", "rgba(0, 0, 0, 0.5)", "rgb(0 0 0 / 50%)", "hsl(200, 10%, 20%)", "transparent", "black"] {
            assert!(valid_color(ok).is_some(), "{ok}");
        }
        for bad in ["", "#ggg", "rgb()", "rgb(1)", "rgb(1,2,3", "currentColor;", "red blue", "calc(1px)", "banana", "inherit", "var(--x)"] {
            assert!(valid_color(bad).is_none(), "{bad}");
        }
    }
}
