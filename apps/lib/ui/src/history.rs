//! Undo and redo for a program's content (`docs/behaviour.md`, "Undo").
//!
//! A [`History`] keeps snapshots of whatever a program says its content
//! is. Each change is recorded with what it was; changes of the same kind
//! that follow each other closely (typing in one field) join into one
//! step, so undo goes back a word or a pause at a time.

use std::time::{Duration, Instant};

/// Changes closer together than this, of the same kind, are one step.
pub const JOIN_WITHIN: Duration = Duration::from_millis(1200);
/// At least this many steps are kept.
pub const STEPS: usize = 200;

/// Undo and redo over snapshots of `T`.
pub struct History<T> {
    undo: Vec<Step<T>>,
    redo: Vec<T>,
    /// The kind and time of the last change, to join the next to it.
    last: Option<(&'static str, Instant)>,
}

struct Step<T> {
    before: T,
    /// What the step was: shown as "Undo typing", say.
    what: &'static str,
}

impl<T> Default for History<T> {
    fn default() -> Self {
        Self {
            undo: Vec::new(),
            redo: Vec::new(),
            last: None,
        }
    }
}

impl<T> History<T> {
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a change about to be made, `what` it is, with `before`, the
    /// content as it is now. Joins it to the last change if that was of
    /// the same kind and recent. Redo is lost, as everywhere.
    pub fn record(&mut self, what: &'static str, before: T) {
        self.record_at(what, before, Instant::now());
    }

    fn record_at(&mut self, what: &'static str, before: T, now: Instant) {
        self.redo.clear();
        let joins = self.last.is_some_and(|(kind, at)| {
            kind == what && now.saturating_duration_since(at) < JOIN_WITHIN
        });
        self.last = Some((what, now));
        if joins && !self.undo.is_empty() {
            return;
        }
        self.undo.push(Step { before, what });
        if self.undo.len() > STEPS {
            self.undo.remove(0);
        }
    }

    /// Ends the current step: the next change starts a new one, whatever
    /// its kind (the caret moved, the field lost focus).
    pub fn break_step(&mut self) {
        self.last = None;
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// What undo would undo, as "typing".
    pub fn undo_what(&self) -> Option<&'static str> {
        self.undo.last().map(|step| step.what)
    }

    /// Goes back a step from `now`, the content as it is: returns what
    /// the content was before it.
    pub fn undo(&mut self, now: T) -> Option<T> {
        let step = self.undo.pop()?;
        self.redo.push(now);
        self.last = None;
        Some(step.before)
    }

    /// Goes forward a step from `now`: returns what the content was after
    /// it.
    pub fn redo(&mut self, now: T) -> Option<T> {
        let after = self.redo.pop()?;
        self.undo.push(Step {
            before: now,
            what: "change",
        });
        self.last = None;
        Some(after)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typing_joins_and_undo_goes_back_and_forth() {
        let mut history = History::new();
        let start = Instant::now();
        let mut text = String::new();
        for (i, c) in "hi".chars().enumerate() {
            history.record_at(
                "typing",
                text.clone(),
                start + Duration::from_millis(i as u64 * 100),
            );
            text.push(c);
        }
        // A pause: a new step.
        history.record_at("typing", text.clone(), start + Duration::from_secs(5));
        text.push('!');
        assert_eq!(history.undo_what(), Some("typing"));
        text = history.undo(text).unwrap();
        assert_eq!(text, "hi");
        text = history.undo(text).unwrap();
        assert_eq!(text, "");
        assert!(!history.can_undo());
        text = history.redo(text).unwrap();
        assert_eq!(text, "hi");
        text = history.redo(text).unwrap();
        assert_eq!(text, "hi!");
        // A new change after undo loses redo.
        text = history.undo(text).unwrap();
        history.record("delete", text.clone());
        assert!(!history.can_redo());
    }
}
