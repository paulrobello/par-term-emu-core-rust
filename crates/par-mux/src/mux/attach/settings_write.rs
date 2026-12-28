//! The settings dialog's config writes: one `[client]` key set in the
//! user's `config.toml` in place (herdr's `config::write_edit`), every
//! other byte — comments, layout, unrelated keys — preserved. A file that
//! does not parse is never overwritten.

use crate::mux::theme::{normalize, Rgb, COLOR_KEYS};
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
    /// An array of tables (`[[client.popup]]`): each entry's fields as
    /// `(name, value)` string or integer pairs. Empty writes `key = []`.
    Tables(Vec<Vec<(String, TableField)>>),
}

/// One field of a [`SettingValue::Tables`] entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TableField {
    Str(String),
    Int(i64),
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
    let inline = doc["client"].is_inline_table();
    let client = table_like(&mut doc["client"], "client")?;
    if let SettingValue::Tables(entries) = value {
        if entries.is_empty() {
            // An empty array, not a removed key: a reload keeps the live
            // value for an ABSENT key, so only `key = []` clears it.
            client.remove(key);
            client.insert(key, toml_edit::value(toml_edit::Array::new()));
        } else {
            let mut tables = toml_edit::ArrayOfTables::new();
            for fields in entries {
                let mut table = toml_edit::Table::new();
                for (name, field) in fields {
                    table[name.as_str()] = match field {
                        TableField::Str(s) => toml_edit::value(s.as_str()),
                        TableField::Int(n) => toml_edit::value(*n),
                    };
                }
                tables.push(table);
            }
            let mut item = toml_edit::Item::ArrayOfTables(tables);
            // An inline table cannot serialise an array of tables.
            if inline {
                item.make_value();
            }
            put(client, key, item);
        }
        return Ok(doc.to_string());
    }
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
        SettingValue::Tables(_) => unreachable!("written above"),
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

/// Replace the file at `path` with `edit` of its text (empty when absent),
/// atomically, keeping its mode and writing through a symlink. An `Err`
/// writes nothing.
fn rewrite(path: &Path, edit: impl FnOnce(&str) -> Result<String, String>) -> Result<(), String> {
    let text = read_or_empty(path)?;
    let updated = edit(&text)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|err| format!("{}: {err}", parent.display()))?;
    }
    crate::mux::integrations::save_config_atomic(path, &updated)
        .map_err(|err| format!("{}: {err}", path.display()))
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
        for (key, color) in COLOR_KEYS.iter().zip(save.colors) {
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
            // Comments a blank line sets apart from the header are about
            // the file, not the theme: they move to whatever follows.
            let removed = themes
                .as_table()
                .and_then(|themes| themes.get(name))
                .and_then(Item::as_table)
                .and_then(|table| {
                    let prefix = table.decor().prefix()?.as_str()?;
                    let mut end = 0;
                    let mut kept = 0;
                    for line in prefix.split_inclusive('\n') {
                        end += line.len();
                        if line.trim().is_empty() {
                            kept = end;
                        }
                    }
                    let kept = prefix[..kept].to_string();
                    Some((kept, table.position()?)).filter(|(kept, _)| kept.contains('#'))
                });
            table_like(themes, "themes")?.remove(name);
            if let Some((kept, position)) = removed {
                carry_comments(&mut doc, &kept, position);
            }
        }
        repoint(&mut doc, name, base)?;
        Ok(doc.to_string())
    })
}

/// Put `kept` ahead of the first table after `position`, else at the end.
fn carry_comments(doc: &mut DocumentMut, kept: &str, position: isize) {
    fn positions(table: &Table, out: &mut Vec<isize>) {
        for (_, item) in table.iter() {
            if let Some(child) = item.as_table() {
                out.extend(child.position().filter(|_| !child.is_implicit()));
                positions(child, out);
            }
        }
    }
    fn prepend(table: &mut Table, at: isize, kept: &str) -> bool {
        for (_, item) in table.iter_mut() {
            let Some(child) = item.as_table_mut() else {
                continue;
            };
            if child.position() == Some(at) && !child.is_implicit() {
                let old = child
                    .decor()
                    .prefix()
                    .and_then(|p| p.as_str())
                    .unwrap_or("");
                let joined = format!("{kept}{}", old.trim_start_matches('\n'));
                child.decor_mut().set_prefix(joined);
                return true;
            }
            if prepend(child, at, kept) {
                return true;
            }
        }
        false
    }
    let mut all = Vec::new();
    positions(doc.as_table(), &mut all);
    let next = all.into_iter().filter(|at| *at > position).min();
    if !next.is_some_and(|at| prepend(doc.as_table_mut(), at, kept)) {
        let trailing = doc.trailing().as_str().unwrap_or("").to_string();
        doc.set_trailing(format!("{trailing}\n{kept}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
            .recv_timeout(std::time::Duration::from_secs(5))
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
                use_in: Some("theme"),
            },
        )
        .unwrap();
        kept("[themes.mine]");
    }

    /// r1-restart-07: an inline `client` table loads, so it is writable.
    #[test]
    fn write_client_key_writes_into_an_inline_client_table() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "client = { sidebar-width = 20 }\n").unwrap();
        let popup = |key: &str| {
            SettingValue::Tables(vec![vec![
                ("key".to_string(), TableField::Str(key.to_string())),
                ("command".to_string(), TableField::Str("top".to_string())),
            ]])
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
        for key in ["G", "H"] {
            write_client_key(&path, "popup", &popup(key)).unwrap();
            let client = load();
            assert_eq!(client.sidebar_width, Some(20));
            assert_eq!(client.sidebar_on_launch, Some(false));
            assert_eq!(client.notify_states, Some(vec!["blocked".to_string()]));
            let popups = client.popup.unwrap();
            assert_eq!(popups.len(), 1);
            assert_eq!(popups[0].key, key);
        }
        write_client_key(&path, "popup", &SettingValue::Tables(Vec::new())).unwrap();
        assert_eq!(load().popup, Some(Vec::new()));
    }
}
