//! Saved searches, kept in the settings.

use notedeck_types::SavedSearch;
use tauri::State;

use crate::state::AppState;

const MAX_SAVED: usize = 100;

/// Add `search`, or replace the one of the same name in its place.
fn put(list: &mut Vec<SavedSearch>, mut search: SavedSearch) -> Result<(), String> {
    search.name = search.name.trim().to_string();
    search.query = search.query.trim().to_string();
    if search.name.is_empty() || search.query.is_empty() {
        return Err("A saved search needs a name and something to search for".into());
    }
    let full = list.len() >= MAX_SAVED;
    match list.iter_mut().find(|s| s.name == search.name) {
        Some(old) => *old = search,
        None if full => return Err(format!("There are already {MAX_SAVED} saved searches")),
        None => list.push(search),
    }
    Ok(())
}

fn change(state: &AppState, f: impl FnOnce(&mut Vec<SavedSearch>) -> Result<(), String>) -> Result<Vec<SavedSearch>, String> {
    let list = {
        let mut config = state.config.lock().unwrap_or_else(|e| e.into_inner());
        f(&mut config.saved_searches)?;
        config.saved_searches.clone()
    };
    state.save_config()?;
    Ok(list)
}

/// The list as it is now: another window may have changed it.
#[tauri::command]
pub fn saved_searches(state: State<AppState>) -> Vec<SavedSearch> {
    state.config.lock().unwrap_or_else(|e| e.into_inner()).saved_searches.clone()
}

#[tauri::command]
pub fn save_search(state: State<AppState>, search: SavedSearch) -> Result<Vec<SavedSearch>, String> {
    change(&state, |list| put(list, search))
}

#[tauri::command]
pub fn delete_search(state: State<AppState>, name: String) -> Result<Vec<SavedSearch>, String> {
    change(&state, |list| {
        list.retain(|s| s.name != name);
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(name: &str, query: &str) -> SavedSearch {
        SavedSearch { name: name.into(), query: query.into(), match_case: false, whole_word: false }
    }

    #[test]
    fn a_name_is_saved_once_and_empty_ones_are_refused() {
        let mut list = Vec::new();
        put(&mut list, s(" a ", "x")).unwrap();
        put(&mut list, s("b", "y")).unwrap();
        put(&mut list, s("a", "z")).unwrap();
        assert_eq!(list, [s("a", "z"), s("b", "y")]);
        assert!(put(&mut list, s(" ", "x")).is_err());
        assert!(put(&mut list, s("c", "  ")).is_err());
    }

    #[test]
    fn an_old_config_has_no_saved_searches_and_writes_none() {
        let cfg: notedeck_types::Config = serde_json::from_str(r#"{"roots":[]}"#).unwrap();
        assert!(cfg.saved_searches.is_empty());
        assert!(!serde_json::to_string(&cfg).unwrap().contains("saved_searches"));
    }
}
