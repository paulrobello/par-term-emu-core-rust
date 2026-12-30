//! Comments in `config.toml` when a table is removed. `toml_edit` keeps all
//! the text above a header in that table's decor, so removing the table would
//! take comments that are about the file with it.

use toml_edit::{DocumentMut, Table};

/// The comments above `table`'s header that a blank line sets apart from it,
/// and the table's position. They are about the file, not the table: hand them
/// to [`carry_comments`] once the table is gone. A comment directly above the
/// header describes the table and goes with it.
pub(crate) fn set_apart_comments(table: &Table) -> Option<(String, isize)> {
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
}

/// Put `kept` ahead of the first table after `position`, else at the end.
pub(crate) fn carry_comments(doc: &mut DocumentMut, kept: &str, position: isize) {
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
