// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The candidate `air-defaults` file: the committed file with the fitted
//! values written in, the frozen reference and every other value left as
//! they are, and a provenance that says which sources fed each value and
//! which rest on a weak source. A candidate: the owner decides whether it
//! replaces the defaults, after the pictures.

/// One value written.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Written {
    pub key: String,
    pub before: String,
    pub after: String,
    pub sources: Vec<String>,
    /// Why a fit rests on a weak source, if it does.
    pub weak: Option<String>,
}

/// Replace `key = …` in table `[section]` of `text` (the first table of
/// that name, not `[reference.…]`), returning the value replaced.
pub fn set(text: &mut String, section: &str, key: &str, value: &str) -> Result<String, String> {
    let header = format!("[{section}]");
    let mut out = String::with_capacity(text.len());
    let mut inside = false;
    let mut before = None;
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with('[') {
            inside = t == header;
        }
        if inside && before.is_none() {
            if let Some((k, v)) = t.split_once('=') {
                if k.trim() == key {
                    before = Some(v.trim().to_string());
                    out.push_str(&format!("{key} = {value}\n"));
                    continue;
                }
            }
        }
        out.push_str(line);
        out.push('\n');
    }
    let before = before.ok_or_else(|| format!("no {key} in [{section}]"))?;
    *text = out;
    Ok(before)
}

/// Replace the `[provenance]` table (up to the next table) by `table`.
pub fn set_provenance(text: &mut String, table: &str) -> Result<(), String> {
    let start = text.find("[provenance]").ok_or("no [provenance]")?;
    let rest = &text[start + 1..];
    let end = rest
        .find("\n[")
        .map(|i| start + 1 + i + 1)
        .ok_or("nothing after [provenance]")?;
    // Keep the comment lines that open the next table.
    let mut cut = end;
    let before_next = &text[start..end];
    if let Some(i) = before_next.rfind("\n\n") {
        cut = start + i + 2;
    }
    text.replace_range(start..cut, table);
    Ok(())
}

/// A TOML float array.
pub fn array(v: &[f64]) -> String {
    format!(
        "[{}]",
        v.iter()
            .map(|x| format!("{x:?}"))
            .collect::<Vec<_>>()
            .join(", ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_value_is_set_in_its_table_only() {
        let mut t = "[a]\nx = 1.0\n[reference.a]\nx = 1.0\n".to_string();
        assert_eq!(set(&mut t, "a", "x", "2.0").as_deref(), Ok("1.0"));
        assert_eq!(t, "[a]\nx = 2.0\n[reference.a]\nx = 1.0\n");
        assert!(set(&mut t, "a", "y", "2.0").is_err());
    }
}
