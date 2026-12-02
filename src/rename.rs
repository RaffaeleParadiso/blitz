//! Renaming many files at once from a pattern.
//!
//! The pattern describes the new name without its extension (which is always
//! kept): `{name}` stands for the old name, `{n}` for a running number and
//! `{n:3}` for the number padded to three digits. A find / replace pair is
//! applied afterwards.

use std::collections::HashSet;

/// Splits "photo.final.jpg" into ("photo.final", ".jpg"). Dotfiles have no extension.
pub fn split(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    }
}

/// The new name for each of `names`, in order.
pub fn plan(names: &[String], pattern: &str, find: &str, replace: &str) -> Vec<String> {
    names
        .iter()
        .enumerate()
        .map(|(i, old)| {
            let (stem, ext) = split(old);
            let mut out = String::new();
            let mut rest = pattern;
            while let Some(open) = rest.find('{') {
                out.push_str(&rest[..open]);
                let Some(close) = rest[open..].find('}') else {
                    out.push_str(&rest[open..]);
                    rest = "";
                    break;
                };
                let token = &rest[open + 1..open + close];
                match token.split_once(':') {
                    _ if token == "name" => out.push_str(stem),
                    _ if token == "n" => out.push_str(&(i + 1).to_string()),
                    Some(("n", width)) => {
                        let width = width.parse::<usize>().unwrap_or(1).min(12);
                        out.push_str(&format!("{:0width$}", i + 1));
                    }
                    // Anything else is kept as typed.
                    _ => out.push_str(&rest[open..=open + close]),
                }
                rest = &rest[open + close + 1..];
            }
            out.push_str(rest);
            if !find.is_empty() {
                out = out.replace(find, replace);
            }
            format!("{}{ext}", out.trim())
        })
        .collect()
}

/// Why the planned names cannot be applied, if they cannot.
pub fn problem(new: &[String]) -> Option<String> {
    let illegal: &[char] = if cfg!(windows) { &['\\', '/', ':', '*', '?', '"', '<', '>', '|'] } else { &['/'] };
    let mut seen = HashSet::new();
    for name in new {
        let (stem, _) = split(name);
        if stem.trim().is_empty() || name == "." || name == ".." {
            return Some("A name would be empty.".to_string());
        }
        if name.contains(illegal) {
            return Some(format!("“{name}” contains a character that is not allowed in names."));
        }
        let key = if cfg!(windows) { name.to_lowercase() } else { name.clone() };
        if !seen.insert(key) {
            return Some(format!("Two items would both be called “{name}”. Add {{n}} to number them."));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn patterns() {
        let old = names(&["IMG_1.jpg", "IMG_2.jpg", "notes"]);
        assert_eq!(plan(&old, "{name}", "", ""), old);
        assert_eq!(plan(&old, "Trip {n:3}", "", ""), ["Trip 001.jpg", "Trip 002.jpg", "Trip 003"]);
        assert_eq!(plan(&old, "{n} - {name}", "", ""), ["1 - IMG_1.jpg", "2 - IMG_2.jpg", "3 - notes"]);
        assert_eq!(plan(&old, "{name}", "IMG_", "photo "), ["photo 1.jpg", "photo 2.jpg", "notes"]);
        // Unknown or unfinished tokens are left alone.
        assert_eq!(plan(&names(&["a.txt"]), "{date} {name", "", ""), ["{date} {name.txt"]);
    }

    #[test]
    fn problems() {
        assert_eq!(problem(&names(&["a.txt", "b.txt"])), None);
        assert!(problem(&names(&["same.txt", "same.txt"])).is_some());
        assert!(problem(&names(&[".txt"])).is_none(), "a dotfile is a name, not an empty one");
        assert!(problem(&names(&["  .txt"])).is_some());
        assert!(problem(&names(&["a/b"])).is_some());
    }
}
