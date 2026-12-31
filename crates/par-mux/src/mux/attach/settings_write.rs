//! The settings dialog's config writes: one `[client]` key set in the
//! user's `config.toml` in place (herdr's `config::write_edit`), every
//! other byte — comments, layout, unrelated keys — preserved. A file that
//! does not parse is never overwritten.

use crate::mux::popup::{PopupEntry, PopupSize, SizeSpec};
use crate::mux::theme::{normalize, Rgb, COLOR_KEYS};
use crate::mux::toml_comments::{carry_comments, set_apart_comments};
use std::path::Path;
use toml_edit::{DocumentMut, Item, Key, Table, TableLike, Value};

/// One `[client]` value the dialog writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SettingValue {
    Bool(bool),
    Str(String),
    Int(i64),
    List(Vec<String>),
    /// An array of arrays (the `agent-rows` token lines).
    Rows(Vec<Vec<String>>),
}

/// `text` with `[client] <key> = value` set: the key's existing entry is
/// replaced in place (its decor kept), else it is appended to the
/// `[client]` table, which is created when absent. `Err` names a parse
/// failure — the caller writes nothing then.
pub(crate) fn set_client_key(
    text: &str,
    key: &str,
    value: &SettingValue,
) -> Result<String, String> {
    let mut doc: toml_edit::DocumentMut = text
        .parse()
        .map_err(|err| format!("config.toml does not parse: {err}"))?;
    if !doc.contains_key("client") {
        doc["client"] = toml_edit::table();
    }
    let client = table_like(&mut doc["client"], "client")?;
    let new = match value {
        SettingValue::Bool(b) => toml_edit::value(*b),
        SettingValue::Str(s) => toml_edit::value(s.as_str()),
        SettingValue::Int(n) => toml_edit::value(*n),
        SettingValue::List(items) => {
            let mut array = toml_edit::Array::new();
            for item in items {
                array.push(item.as_str());
            }
            toml_edit::value(array)
        }
        SettingValue::Rows(lines) => {
            let mut outer = toml_edit::Array::new();
            for line in lines {
                let mut inner = toml_edit::Array::new();
                for item in line {
                    inner.push(item.as_str());
                }
                outer.push(inner);
            }
            toml_edit::value(outer)
        }
    };
    match client.get_mut(key).and_then(|item| item.as_value_mut()) {
        // Keep the entry's own decor (an inline comment after it).
        Some(existing) => {
            let decor = existing.decor().clone();
            if let Ok(mut value) = new.into_value() {
                *value.decor_mut() = decor;
                *existing = value;
            }
        }
        None => put(client, key, new),
    }
    Ok(doc.to_string())
}

/// `table[key] = item`: an existing entry keeps its key and the key's decor.
fn put(table: &mut dyn TableLike, key: &str, item: Item) {
    match table.get_mut(key) {
        Some(existing) => *existing = item,
        None => {
            table.insert(key, item);
        }
    }
}

/// Set `[client] <key>` in the file at `path` (created when absent).
pub(crate) fn write_client_key(path: &Path, key: &str, value: &SettingValue) -> Result<(), String> {
    rewrite(path, |text| set_client_key(text, key, value))
}

/// Add `entry` to the list `[client] <key>` of the file at `path` (`on`), or
/// remove it, against the list the file holds: `live` stands in while the key
/// is absent. An added entry goes before the first that `order` ranks after
/// it.
pub(crate) fn toggle_client_list_entry(
    path: &Path,
    key: &str,
    entry: &str,
    on: bool,
    live: &[String],
    order: &[&str],
) -> Result<(), String> {
    rewrite(path, |text| {
        let mut doc = parse_doc(text)?;
        let held = doc
            .get_mut("client")
            .and_then(Item::as_table_like_mut)
            .and_then(|client| client.get_mut(key));
        let Some(held) = held else {
            let value = SettingValue::List(live.to_vec());
            let text = set_client_key(text, key, &value)?;
            return toggle_in_text(&text, key, entry, on, order);
        };
        let list = held
            .as_array_mut()
            .ok_or_else(|| format!("config.toml's `{key}` is not a list"))?;
        toggle_entry(list, entry, on, order);
        Ok(doc.to_string())
    })
}

/// [`toggle_entry`] on the `[client] <key>` array `text` holds.
fn toggle_in_text(
    text: &str,
    key: &str,
    entry: &str,
    on: bool,
    order: &[&str],
) -> Result<String, String> {
    let mut doc = parse_doc(text)?;
    let client = table_like(&mut doc["client"], "client")?;
    if let Some(list) = client.get_mut(key).and_then(Item::as_array_mut) {
        toggle_entry(list, entry, on, order);
    }
    Ok(doc.to_string())
}

/// Add or remove one entry of `list`. A comment stays by the entry it
/// follows.
fn toggle_entry(list: &mut toml_edit::Array, entry: &str, on: bool, order: &[&str]) {
    let raw = |raw: Option<&toml_edit::RawString>| {
        raw.and_then(toml_edit::RawString::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let held = |list: &toml_edit::Array| list.iter().position(|v| v.as_str() == Some(entry));
    if !on {
        while let Some(at) = held(list) {
            let gone = list.remove(at);
            // The comments around the entry stay: what stood before it, what
            // stood between it and its comma or the closing bracket, and what
            // was written after that comma, which the next one holds.
            let before = raw(gone.decor().prefix());
            let behind = raw(gone.decor().suffix());
            let after = match list.get_mut(at) {
                Some(next) => raw(next.decor().prefix()),
                None => raw(Some(list.trailing())),
            };
            // Each comment ends its own line, so joined ones stay apart.
            let kept = [&before, &behind, &after]
                .into_iter()
                .filter(|part| part.contains('#'))
                .cloned()
                .reduce(|all, part| format!("{}\n{}", all.trim_end(), part.trim_start()))
                .unwrap_or(before);
            match list.get_mut(at) {
                Some(next) if kept.contains('#') || at == 0 => next.decor_mut().set_prefix(kept),
                None if kept.contains('#') => list.set_trailing(kept),
                _ => {}
            }
        }
        return;
    }
    if held(list).is_some() {
        return;
    }
    let rank = |name: Option<&str>| order.iter().position(|known| Some(*known) == name);
    let at = list
        .iter()
        .position(|v| rank(v.as_str()) > rank(Some(entry)))
        .unwrap_or(list.len());
    // The break and indent an entry of this list starts with.
    let lead = list.iter().last().map(|v| raw(v.decor().prefix()));
    let lead = match lead.as_deref().and_then(|p| p.rfind('\n').map(|i| &p[i..])) {
        Some(lead) => lead.to_string(),
        None if list.is_empty() => String::new(),
        None => " ".to_string(),
    };
    let mut value = Value::from(entry);
    if let Some(next) = list.get_mut(at) {
        let before = raw(next.decor().prefix());
        next.decor_mut().set_prefix(lead.clone());
        value.decor_mut().set_prefix(before);
    } else {
        value.decor_mut().set_prefix(lead.clone());
        if let Some(last) = at.checked_sub(1).and_then(|i| list.get_mut(i)) {
            let after = raw(last.decor().suffix());
            if after.contains('\n') {
                // No trailing comma: what closed the list follows the new one.
                last.decor_mut().set_suffix("");
                if after.contains('#') {
                    value
                        .decor_mut()
                        .set_prefix(format!("{}{lead}", after.trim_end()));
                }
                value.decor_mut().set_suffix("\n");
            }
        }
        let trailing = raw(Some(list.trailing()));
        if trailing.contains('#') {
            value
                .decor_mut()
                .set_prefix(format!("{}{lead}", trailing.trim_end()));
            list.set_trailing("\n");
        }
    }
    list.insert_formatted(at, value);
}

/// One change to the file's `[[client.popup]]` list. An existing entry is
/// named by its key, never by a position another writer may have moved.
#[derive(Debug, Clone, Copy)]
pub(crate) enum PopupEdit<'a> {
    Add(&'a PopupEntry),
    Replace(&'a str, &'a PopupEntry),
    Remove(&'a str),
}

/// Why a [`PopupEdit`] wrote nothing.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PopupError {
    /// The entry to change is no longer in the file.
    Gone,
    /// The list the edit would leave does not validate.
    Refused(String),
    /// The file could not be read, parsed or written.
    Write(String),
}

/// Apply `edit` to the popup list found in the file at `path`; every other
/// entry, comment and key stays as written.
pub(crate) fn edit_popups(path: &Path, edit: PopupEdit<'_>) -> Result<(), PopupError> {
    let mut refused = None;
    rewrite(path, |text| {
        edit_popup_text(text, edit).map_err(|err| {
            refused = Some(err);
            String::new()
        })
    })
    .map_err(|err| refused.unwrap_or(PopupError::Write(err)))
}

/// The popup entries as `text` spells them, in file order.
fn popups_in(text: &str) -> Result<Vec<PopupEntry>, String> {
    #[derive(Default, serde::Deserialize)]
    struct Client {
        #[serde(default)]
        popup: Vec<PopupEntry>,
    }
    #[derive(serde::Deserialize)]
    struct File {
        #[serde(default)]
        client: Client,
    }
    toml::from_str::<File>(text)
        .map(|file| file.client.popup)
        .map_err(|err| format!("config.toml's popup list does not read: {err}"))
}

fn edit_popup_text(text: &str, edit: PopupEdit<'_>) -> Result<String, PopupError> {
    let mut doc = parse_doc(text).map_err(PopupError::Write)?;
    let mut entries = popups_in(text).map_err(PopupError::Write)?;
    let find = |entries: &[PopupEntry], key: &str| {
        entries
            .iter()
            .position(|entry| entry.key == key)
            .ok_or(PopupError::Gone)
    };
    // The entry's place, and what it held before.
    let (at, old) = match edit {
        PopupEdit::Add(new) => {
            entries.push(new.clone());
            (entries.len() - 1, None)
        }
        PopupEdit::Replace(key, new) => {
            let at = find(&entries, key)?;
            let old = std::mem::replace(&mut entries[at], new.clone());
            (at, Some(old))
        }
        PopupEdit::Remove(key) => (find(&entries, key)?, None),
    };
    // A removal is not validated: it is how a bad entry gets out.
    if !matches!(edit, PopupEdit::Remove(_)) {
        crate::mux::popup::validate(&entries).map_err(PopupError::Refused)?;
    }
    if !doc.contains_key("client") {
        doc["client"] = toml_edit::table();
    }
    let inline = doc["client"].is_inline_table();
    let client = table_like(&mut doc["client"], "client").map_err(PopupError::Write)?;
    let empty = client
        .get("popup")
        .is_none_or(|item| item.as_array().is_some_and(toml_edit::Array::is_empty));
    match edit {
        // An inline table cannot hold `[[client.popup]]`.
        PopupEdit::Add(new) if empty && !inline => {
            let mut table = Table::new();
            set_popup_fields(&mut table, &PopupEntry::default(), new);
            // A comment above `popup = []` moves to the table.
            let above = client
                .key("popup")
                .and_then(|key| key.leaf_decor().prefix()?.as_str().map(str::to_string))
                .filter(|prefix| prefix.contains('#'));
            if let Some(above) = above {
                table.decor_mut().set_prefix(format!("\n{above}"));
            }
            let mut tables = toml_edit::ArrayOfTables::new();
            tables.push(table);
            client.remove("popup");
            client.insert("popup", Item::ArrayOfTables(tables));
        }
        _ => match client.get_mut("popup") {
            Some(Item::ArrayOfTables(tables)) => match (edit, old) {
                (PopupEdit::Add(new), _) => {
                    let mut table = Table::new();
                    set_popup_fields(&mut table, &PopupEntry::default(), new);
                    tables.push(table);
                }
                (PopupEdit::Replace(_, new), Some(old)) => {
                    if let Some(table) = tables.get_mut(at) {
                        set_popup_fields(table, &old, new);
                    }
                }
                _ => {
                    tables.remove(at);
                    if tables.is_empty() {
                        // An empty array, not a removed key: a reload keeps
                        // the live value for an ABSENT key.
                        client.remove("popup");
                        client.insert("popup", toml_edit::value(toml_edit::Array::new()));
                    }
                }
            },
            Some(Item::Value(Value::Array(array))) => match (edit, old) {
                (PopupEdit::Add(new), _) => array.push(inline_popup(new)),
                (PopupEdit::Replace(_, new), Some(old)) => {
                    if let Some(table) = array.get_mut(at).and_then(Value::as_inline_table_mut) {
                        if set_popup_fields(table, &old, new) {
                            table.fmt();
                        }
                    }
                }
                _ => {
                    let removed = array.remove(at);
                    // The new first entry sits where the old one did.
                    let first = array.get_mut(0).filter(|_| at == 0);
                    if let (Some(first), Some(prefix)) = (first, removed.decor().prefix()) {
                        first.decor_mut().set_prefix(prefix.clone());
                    }
                }
            },
            None => {
                if let PopupEdit::Add(new) = edit {
                    let mut array = toml_edit::Array::new();
                    array.push(inline_popup(new));
                    client.insert("popup", toml_edit::value(array));
                }
            }
            Some(_) => {
                return Err(PopupError::Write(
                    "config.toml's `popup` is not a list".to_string(),
                ))
            }
        },
    }
    Ok(doc.to_string())
}

fn inline_popup(entry: &PopupEntry) -> Value {
    let mut table = toml_edit::InlineTable::new();
    set_popup_fields(&mut table, &PopupEntry::default(), entry);
    table.fmt();
    Value::InlineTable(table)
}

/// Set the fields in which `new` differs from `old`, each keeping its
/// decor. The dialog's spelling carries no description, so that one is
/// never touched. Returns whether a field came or went.
fn set_popup_fields(table: &mut dyn TableLike, old: &PopupEntry, new: &PopupEntry) -> bool {
    let size = |spec: &Option<SizeSpec>| {
        spec.as_ref()
            .and_then(SizeSpec::size)
            .map(|size| match size {
                PopupSize::Cells(cells) => Value::from(i64::from(cells)),
                PopupSize::Percent(_) => Value::from(size.spell()),
            })
    };
    let fields = [
        (
            "key",
            old.key != new.key,
            Some(Value::from(new.key.as_str())),
        ),
        (
            "command",
            old.command != new.command,
            Some(Value::from(new.command.as_str())),
        ),
        ("width", old.width != new.width, size(&new.width)),
        ("height", old.height != new.height, size(&new.height)),
    ];
    let mut reshaped = false;
    for (name, differs, value) in fields {
        if !differs {
            continue;
        }
        let Some(mut value) = value else {
            reshaped |= table.remove(name).is_some();
            continue;
        };
        match table.get_mut(name).and_then(Item::as_value_mut) {
            Some(existing) => {
                *value.decor_mut() = existing.decor().clone();
                *existing = value;
            }
            None => {
                table.insert(name, Item::Value(value));
                reshaped = true;
            }
        }
    }
    reshaped
}

/// Every write here goes through this: `edit` of the file's text, under
/// the config lock. An `Err` writes nothing.
fn rewrite(path: &Path, edit: impl FnOnce(&str) -> Result<String, String>) -> Result<(), String> {
    crate::mux::config::edit_config_file(path, edit)
}

fn read_or_empty(path: &Path) -> Result<String, String> {
    match crate::mux::config::read_config_text(path) {
        Ok(text) => Ok(text),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(err) => Err(format!("{}: {err}", path.display())),
    }
}

/// One custom theme as the editor saves it.
pub(crate) struct ThemeSave<'a> {
    /// The name it has in the file; `None` for a new theme.
    pub original: Option<&'a str>,
    pub name: &'a str,
    pub base: &'a str,
    /// In [`COLOR_KEYS`] order; `None` leaves the colour to the base.
    pub colors: &'a [Option<Rgb>; 11],
    /// `colors` as the editor opened them: a slot it left alone keeps
    /// what the file says now.
    pub opened: &'a [Option<Rgb>; 11],
    /// The `[client]` key to point at the theme.
    pub use_in: Option<&'a str>,
}

/// The `[client]` keys that name a theme.
const THEME_KEYS: [&str; 3] = ["theme", "theme-dark", "theme-light"];

fn parse_doc(text: &str) -> Result<DocumentMut, String> {
    text.parse()
        .map_err(|err| format!("config.toml does not parse: {err}"))
}

/// Whether the file has a `[themes.<name>]`, valid or not.
pub(crate) fn theme_in_file(path: &Path, name: &str) -> bool {
    read_or_empty(path)
        .and_then(|text| parse_doc(&text))
        .is_ok_and(|doc| {
            doc.get("themes")
                .and_then(Item::as_table_like)
                .is_some_and(|themes| themes.contains_key(name))
        })
}

fn table_like<'a>(item: &'a mut Item, name: &str) -> Result<&'a mut dyn TableLike, String> {
    item.as_table_like_mut()
        .ok_or_else(|| format!("config.toml's `{name}` is not a table"))
}

/// Rename `from` in place: the entry keeps its position and the comments
/// around its key.
fn rename_key(item: &mut Item, from: &str, to: &str) {
    // Re-inserting every key from `from` on, in order, keeps the order.
    macro_rules! rename {
        ($table:expr) => {{
            let keys: Vec<String> = $table
                .iter()
                .map(|(key, _)| key.to_string())
                .skip_while(|key| key != from)
                .collect();
            for name in keys {
                let Some((key, value)) = $table.remove_entry(&name) else {
                    continue;
                };
                let key = if name == from {
                    Key::new(to).with_leaf_decor(key.leaf_decor().clone())
                } else {
                    key
                };
                $table.insert_formatted(&key, value);
            }
        }};
    }
    match item {
        Item::Table(table) => rename!(table),
        Item::Value(Value::InlineTable(table)) => rename!(table),
        _ => {}
    }
}

/// Set a string, keeping the entry's own decor.
fn set_string(table: &mut dyn TableLike, key: &str, value: &str) {
    match table.get_mut(key).and_then(Item::as_value_mut) {
        Some(existing) => {
            let decor = existing.decor().clone();
            *existing = value.into();
            *existing.decor_mut() = decor;
        }
        None => {
            table.insert(key, toml_edit::value(value));
        }
    }
}

/// Point every `[client]` theme key that names `from` at `to`.
fn repoint(doc: &mut DocumentMut, from: &str, to: &str) -> Result<(), String> {
    let Some(client) = doc.get_mut("client") else {
        return Ok(());
    };
    let client = table_like(client, "client")?;
    for key in THEME_KEYS {
        let named = client.get(key).and_then(Item::as_str);
        if named.is_some_and(|value| normalize(value) == from) {
            set_string(client, key, to);
        }
    }
    Ok(())
}

/// Write one custom theme, and every key a rename touches, in one edit.
pub(crate) fn save_theme(path: &Path, save: &ThemeSave<'_>) -> Result<(), String> {
    rewrite(path, |text| {
        let mut doc = parse_doc(text)?;
        if !doc.contains_key("themes") {
            let mut parent = Table::new();
            parent.set_implicit(true);
            doc.insert("themes", Item::Table(parent));
        }
        let themes = table_like(&mut doc["themes"], "themes")?;
        if save.original != Some(save.name) && themes.contains_key(save.name) {
            return Err(format!("a theme named {} already exists", save.name));
        }
        let renamed_from = save.original.filter(|from| *from != save.name);
        if let Some(from) = renamed_from {
            rename_key(&mut doc["themes"], from, save.name);
        }
        let themes = table_like(&mut doc["themes"], "themes")?;
        // A table the file does not have yet takes every colour set.
        let fresh = save.original.is_none() || !themes.contains_key(save.name);
        if !themes.contains_key(save.name) {
            let mut table = Table::new();
            table.insert("base", toml_edit::value(save.base));
            themes.insert(save.name, Item::Table(table));
        }
        let theme = themes
            .get_mut(save.name)
            .ok_or_else(|| "the theme could not be added".to_string())?;
        let mut removed = false;
        let theme_table = table_like(theme, "themes entry")?;
        for ((key, color), opened) in COLOR_KEYS.iter().zip(save.colors).zip(save.opened) {
            if !fresh && color == opened {
                continue;
            }
            let written = theme_table
                .get(key)
                .and_then(Item::as_str)
                .and_then(crate::mux::config::parse_hex_color);
            match *color {
                Some(color) if written == Some(color) => {}
                Some((r, g, b)) => set_string(theme_table, key, &format!("#{r:02x}{g:02x}{b:02x}")),
                None => removed |= theme_table.remove(key).is_some(),
            }
        }
        // The space before `}` belonged to the value that went.
        if let Some(inline) = theme.as_inline_table_mut().filter(|_| removed) {
            if let Some((_, last)) = inline.iter_mut().last() {
                last.decor_mut().set_suffix(" ");
            }
        }
        if let Some(from) = renamed_from {
            repoint(&mut doc, from, save.name)?;
        }
        if let Some(key) = save.use_in {
            if !doc.contains_key("client") {
                doc.insert("client", toml_edit::table());
            }
            set_string(table_like(&mut doc["client"], "client")?, key, save.name);
        }
        Ok(doc.to_string())
    })
}

/// Remove one custom theme; the keys that named it take its base.
pub(crate) fn delete_theme(path: &Path, name: &str, base: &str) -> Result<(), String> {
    rewrite(path, |text| {
        let mut doc = parse_doc(text)?;
        if let Some(themes) = doc.get_mut("themes") {
            let removed = themes
                .as_table()
                .and_then(|themes| themes.get(name))
                .and_then(Item::as_table)
                .and_then(set_apart_comments);
            table_like(themes, "themes")?.remove(name);
            if let Some((kept, position)) = removed {
                carry_comments(&mut doc, &kept, position);
            }
        }
        repoint(&mut doc, name, base)?;
        Ok(doc.to_string())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// r6-attach-10: toggling one entry keeps the list's comments, its layout
    /// and the canonical order.
    #[test]
    fn a_toggled_list_entry_keeps_the_comments() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let order = ["a", "b", "c"];
        let listed = "[client]\nk = [\n  \"a\", # one\n  \"c\", # three\n] # all\n";
        let cases = [
            (listed, "b", true, vec!["a", "b", "c"]),
            (listed, "c", false, vec!["a"]),
            (listed, "a", false, vec!["c"]),
            (
                "[client]\nk = [\n  \"a\" # one\n]\n",
                "c",
                true,
                vec!["a", "c"],
            ),
            (
                "[client]\nk = [\"b\"] # one # three\n",
                "a",
                true,
                vec!["a", "b"],
            ),
            ("[client]\nk = []\n", "a", true, vec!["a"]),
            // No trailing comma: the last comment is the entry's own.
            (
                "[client]\nk = [\n  \"a\", # one\n  \"c\" # three\n]\n",
                "c",
                false,
                vec!["a"],
            ),
            // A comment between an entry and its comma.
            (
                "[client]\nk = [\n  \"a\" # one\n  ,\n  \"c\", # three\n]\n",
                "a",
                false,
                vec!["c"],
            ),
        ];
        for (text, entry, on, want) in cases {
            std::fs::write(&path, text).unwrap();
            toggle_client_list_entry(&path, "k", entry, on, &[], &order).unwrap();
            let out = std::fs::read_to_string(&path).unwrap();
            let doc = parse_doc(&out).unwrap();
            let got: Vec<_> = doc["client"]["k"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(Value::as_str)
                .collect();
            assert_eq!(got, want, "{out}");
            for comment in ["# one", "# three", "# all"] {
                assert_eq!(text.contains(comment), out.contains(comment), "{out}");
            }
        }
        std::fs::write(&path, "[client\n").unwrap();
        assert!(toggle_client_list_entry(&path, "k", "a", true, &[], &order).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "[client\n");
    }

    /// A key replaced in place keeps every comment and unrelated key; a
    /// new key lands in `[client]`; a missing table is created; a file
    /// that does not parse is refused.
    #[test]
    fn set_client_key_preserves_the_user_file() {
        let text = "# my config\n[client]\n# the prefix I like\nprefix = \"C-a\"\nnotify-delivery = \"terminal\" # loud\n\n[daemon]\nexit-empty = false\n";
        let out = set_client_key(
            text,
            "notify-delivery",
            &SettingValue::Str("system".to_string()),
        )
        .unwrap();
        assert_eq!(
            out,
            "# my config\n[client]\n# the prefix I like\nprefix = \"C-a\"\nnotify-delivery = \"system\" # loud\n\n[daemon]\nexit-empty = false\n"
        );
        let out = set_client_key(
            &out,
            "notify-states",
            &SettingValue::List(vec!["blocked".to_string()]),
        )
        .unwrap();
        assert!(out.contains("notify-states = [\"blocked\"]"), "{out}");
        assert!(out.contains("# the prefix I like"), "{out}");
        let parsed: crate::mux::config::ConfigFile = toml::from_str(&out).unwrap();
        assert_eq!(parsed.client.prefix.as_deref(), Some("C-a"));
        assert_eq!(parsed.daemon.exit_empty, Some(false));
        let out = set_client_key(&out, "resize-step", &SettingValue::Int(3)).unwrap();
        let parsed: crate::mux::config::ConfigFile = toml::from_str(&out).unwrap();
        assert_eq!(parsed.client.resize_step, Some(3), "{out}");
        let fresh = set_client_key("", "sidebar-on-launch", &SettingValue::Bool(false)).unwrap();
        assert_eq!(fresh, "[client]\nsidebar-on-launch = false\n");
        assert!(set_client_key("[client\nbroken", "x", &SettingValue::Bool(true)).is_err());
    }

    #[test]
    fn write_client_key_creates_and_updates_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("par-mux").join("config.toml");
        write_client_key(&path, "border-lines", &SettingValue::Str("heavy".into())).unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "[client]\nborder-lines = \"heavy\"\n"
        );
        std::fs::write(&path, "[client\n").unwrap();
        assert!(write_client_key(&path, "border-lines", &SettingValue::Str("x".into())).is_err());
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "[client\n",
            "a broken file is left alone"
        );
    }

    /// A save into a freshly generated file keeps its commented theme
    /// example, and the file still loads without a warning.
    #[test]
    fn saving_into_a_generated_file_keeps_the_theme_example() {
        use crate::mux::config::{load_file_reporting, render, EffectiveConfig};

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let generated = render(&EffectiveConfig::default());
        let example = &generated[generated.find("\n# Custom themes").unwrap()..];
        std::fs::write(&path, &generated).unwrap();

        let mut colors = [None; 11];
        colors[0] = Some((1, 2, 3));
        save_theme(
            &path,
            &ThemeSave {
                original: None,
                name: "mine",
                base: "nord",
                colors: &colors,
                opened: &[None; 11],
                use_in: Some("theme"),
            },
        )
        .unwrap();
        write_client_key(&path, "border-lines", &SettingValue::Str("heavy".into())).unwrap();

        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.ends_with(example), "{text}");
        let (file, ignored) = load_file_reporting(&path).unwrap().unwrap();
        assert_eq!(ignored, Vec::<String>::new());
        assert!(file.themes.contains_key("mine"), "{text}");
        assert_eq!(file.client.theme.as_deref(), Some("mine"));
        assert_eq!(file.client.border_lines.as_deref(), Some("heavy"));
    }

    /// A FIFO at the config path has no writer: a plain read would hang
    /// the dialog.
    #[cfg(unix)]
    #[test]
    fn write_client_key_refuses_a_fifo_without_blocking() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let made = std::process::Command::new("mkfifo").arg(&path).status();
        assert!(made.unwrap().success());
        let (done, result) = std::sync::mpsc::channel();
        let target = path.clone();
        std::thread::spawn(move || {
            let _ = done.send(write_client_key(
                &target,
                "border-lines",
                &SettingValue::Str("heavy".into()),
            ));
        });
        let err = result
            .recv_timeout(crate::mux::test_wait::CEILING)
            .expect("the write blocked on the FIFO")
            .unwrap_err();
        assert!(err.contains("not a regular file"), "{err}");
    }

    /// r1-restart-05: a config a dotfiles manager symlinks is written
    /// through the link, and keeps its mode.
    #[cfg(unix)]
    #[test]
    fn writes_keep_a_symlinked_private_config() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("dots.toml");
        let link = dir.path().join("config.toml");
        std::fs::write(&real, "[client]\nsidebar-width = 20\n").unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let kept = |written: &str| {
            assert!(
                std::fs::symlink_metadata(&link).unwrap().is_symlink(),
                "{written}: the link was replaced"
            );
            let mode = std::fs::metadata(&real).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "{written}: the mode changed");
            let text = std::fs::read_to_string(&real).unwrap();
            assert!(text.contains(written), "{text}");
        };

        write_client_key(&link, "border-lines", &SettingValue::Str("heavy".into())).unwrap();
        kept("border-lines");
        save_theme(
            &link,
            &ThemeSave {
                original: None,
                name: "mine",
                base: "nord",
                colors: &[None; 11],
                opened: &[None; 11],
                use_in: Some("theme"),
            },
        )
        .unwrap();
        kept("[themes.mine]");
    }

    /// r2-new-code-03: the dialog's and the theme editor's writes wait for
    /// the config lock, and write nothing when it stays held.
    #[test]
    fn a_held_config_lock_refuses_every_dialog_write() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let start = "[client]\nresize-step = 2\n";
        std::fs::write(&path, start).unwrap();
        let popup = PopupEntry {
            key: "t".to_string(),
            command: "top".to_string(),
            ..PopupEntry::default()
        };
        let step = SettingValue::Int(3);
        // The other writer: the lock is held while its closure runs.
        let held = crate::mux::config::edit_config_file(&path, |_| {
            let err = write_client_key(&path, "resize-step", &step).unwrap_err();
            assert!(err.contains("another par-mux"), "{err}");
            match edit_popups(&path, PopupEdit::Add(&popup)) {
                Err(PopupError::Write(err)) => assert!(err.contains("another par-mux"), "{err}"),
                other => panic!("{other:?}"),
            }
            assert_eq!(std::fs::read_to_string(&path).unwrap(), start);
            Err("released".to_string())
        });
        assert_eq!(held.unwrap_err(), "released");
        write_client_key(&path, "resize-step", &step).unwrap();
        edit_popups(&path, PopupEdit::Add(&popup)).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            text.contains("resize-step = 3") && text.contains("[[client.popup]]"),
            "{text}"
        );
    }

    /// r1-restart-07: an inline `client` table loads, so it is writable.
    #[test]
    fn write_client_key_writes_into_an_inline_client_table() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "client = { sidebar-width = 20 }\n").unwrap();
        let popup = |key: &str| PopupEntry {
            key: key.to_string(),
            command: "top".to_string(),
            ..PopupEntry::default()
        };
        let load = || {
            let (file, ignored) = crate::mux::config::load_file_reporting(&path)
                .unwrap()
                .unwrap();
            assert_eq!(ignored, Vec::<String>::new());
            file.client
        };

        write_client_key(&path, "sidebar-on-launch", &SettingValue::Bool(false)).unwrap();
        let states = SettingValue::List(vec!["blocked".to_string()]);
        write_client_key(&path, "notify-states", &states).unwrap();
        // Twice: the second write replaces the entry the first one made.
        edit_popups(&path, PopupEdit::Add(&popup("G"))).unwrap();
        for (old, key) in [("G", "G"), ("G", "H")] {
            edit_popups(&path, PopupEdit::Replace(old, &popup(key))).unwrap();
            let client = load();
            assert_eq!(client.sidebar_width, Some(20));
            assert_eq!(client.sidebar_on_launch, Some(false));
            assert_eq!(client.notify_states, Some(vec!["blocked".to_string()]));
            let popups = client.popup.unwrap();
            assert_eq!(popups.len(), 1);
            assert_eq!(popups[0].key, key);
        }
        edit_popups(&path, PopupEdit::Remove("H")).unwrap();
        assert_eq!(load().popup, Some(Vec::new()));
    }
}
