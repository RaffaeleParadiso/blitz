//! The undo / redo history: what each step did, and how it is written to
//! and read back from the settings file so it survives a restart.

use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::ops::Atom;

pub const STORAGE_KEY: &str = "blitz-history";
/// Steps kept in each direction.
pub const MAX_STEPS: usize = 50;

/// One user-visible operation that can be undone and redone.
pub struct Step {
    /// "rename", "move of 3 items", ...
    pub label: String,
    pub atoms: Vec<Atom>,
    /// Some of its files sit in the holding area, which is emptied after a
    /// while and when the app closes. Such steps are never saved.
    pub staged: bool,
    pub at: Instant,
}

impl Step {
    pub fn new(label: impl Into<String>, atoms: Vec<Atom>, staged: bool) -> Self {
        Step { label: label.into(), atoms, staged, at: Instant::now() }
    }

    /// Paths this step keeps inside `holding`.
    pub fn held(&self, holding: &Path) -> Vec<PathBuf> {
        self.atoms
            .iter()
            .filter_map(|a| match a {
                Atom::Move(_, to) if to.starts_with(holding) => Some(to.clone()),
                _ => None,
            })
            .collect()
    }
}

pub fn count(n: usize) -> String {
    if n == 1 { "1 item".to_string() } else { format!("{n} items") }
}

fn clean(path: &Path) -> Option<String> {
    let s = path.to_str()?;
    (!s.contains(['\t', '\n', '\r'])).then(|| s.to_string())
}

fn step_text(tag: &str, step: &Step) -> Option<String> {
    if step.staged || step.label.contains(['\t', '\n']) {
        return None;
    }
    let mut out = format!("{tag}\t{}\n", step.label);
    for atom in &step.atoms {
        match atom {
            Atom::Move(from, to) => out.push_str(&format!("m\t{}\t{}\n", clean(from)?, clean(to)?)),
            Atom::Create(p) => out.push_str(&format!("c\t{}\n", clean(p)?)),
            Atom::Trash(p) => out.push_str(&format!("t\t{}\n", clean(p)?)),
        }
    }
    Some(out)
}

/// Serialises both stacks, oldest step first.
pub fn to_text(undo: &[Step], redo: &[Step]) -> String {
    let mut out = String::new();
    for (tag, steps) in [("undo", undo), ("redo", redo)] {
        for step in steps {
            out.push_str(&step_text(tag, step).unwrap_or_default());
        }
    }
    out
}

/// Reads back `(undo, redo)`; anything malformed is dropped.
pub fn parse(text: &str) -> (Vec<Step>, Vec<Step>) {
    let (mut undo, mut redo) = (Vec::new(), Vec::new());
    let mut current: Option<(bool, Step)> = None;
    let mut flush = |current: &mut Option<(bool, Step)>| {
        if let Some((is_undo, step)) = current.take() {
            if !step.atoms.is_empty() {
                if is_undo { undo.push(step) } else { redo.push(step) }
            }
        }
    };
    for line in text.lines() {
        let mut parts = line.split('\t');
        match (parts.next(), parts.next(), parts.next()) {
            (Some(tag @ ("undo" | "redo")), Some(label), None) => {
                flush(&mut current);
                current = Some((tag == "undo", Step::new(label, Vec::new(), false)));
            }
            (Some("m"), Some(from), Some(to)) => {
                if let Some((_, step)) = &mut current {
                    step.atoms.push(Atom::Move(PathBuf::from(from), PathBuf::from(to)));
                }
            }
            (Some("c"), Some(p), None) => {
                if let Some((_, step)) = &mut current {
                    step.atoms.push(Atom::Create(PathBuf::from(p)));
                }
            }
            (Some("t"), Some(p), None) => {
                if let Some((_, step)) = &mut current {
                    step.atoms.push(Atom::Trash(PathBuf::from(p)));
                }
            }
            _ => {}
        }
    }
    flush(&mut current);
    let trim = |v: &mut Vec<Step>| {
        if v.len() > MAX_STEPS {
            v.drain(..v.len() - MAX_STEPS);
        }
    };
    trim(&mut undo);
    trim(&mut redo);
    (undo, redo)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let p = |s: &str| PathBuf::from(s);
        let undo = vec![
            Step::new("rename", vec![Atom::Move(p("/a/old name.txt"), p("/a/new name.txt"))], false),
            Step::new("copy of 2 items", vec![Atom::Create(p("/b/x")), Atom::Create(p("/b/y"))], false),
            // Steps that rely on the holding area are not saved.
            Step::new("permanent delete of 1 item", vec![Atom::Move(p("/a/z"), p("/hold/1/z"))], true),
        ];
        let redo = vec![Step::new("delete of 1 item", vec![Atom::Trash(p("/c/gone.txt"))], false)];
        let (u, r) = parse(&to_text(&undo, &redo));
        assert_eq!(u.len(), 2);
        assert_eq!((u[0].label.as_str(), &u[0].atoms), ("rename", &undo[0].atoms));
        assert_eq!(u[1].atoms, undo[1].atoms);
        assert_eq!((r.len(), &r[0].atoms), (1, &redo[0].atoms));
    }

    #[test]
    fn ignores_garbage() {
        let (u, r) = parse("hello\nundo\tempty step\nm\tonly-one-field\nredo\tok\nc\t/x\n???\n");
        assert!(u.is_empty());
        assert_eq!(r.len(), 1);
    }

    #[test]
    fn held_paths() {
        let hold = PathBuf::from("/hold");
        let step = Step::new(
            "x",
            vec![Atom::Move("/a/f".into(), "/hold/1/f".into()), Atom::Move("/a/g".into(), "/b/g".into())],
            true,
        );
        assert_eq!(step.held(&hold), [PathBuf::from("/hold/1/f")]);
    }
}
