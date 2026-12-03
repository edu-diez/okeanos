//! Prompts typed while a turn runs (M44), waiting to be sent one at a time.

use std::collections::VecDeque;

/// Queue of prompts behind the running turn, oldest first.
///
/// When the turn ends normally the oldest prompt is released as a normal turn. A cancelled
/// or failed turn *holds* the queue instead: nothing is sent until the user releases it
/// (Enter on an empty composer), edits a prompt (`↑`) or clears it (`Esc`).
#[derive(Debug, Default)]
pub struct PromptQueue {
    items: VecDeque<String>,
    held: bool,
}

impl PromptQueue {
    pub fn push(&mut self, prompt: String) {
        self.items.push_back(prompt);
    }

    /// Put prompts that missed the running turn (steering, M45) in front of the others, in
    /// their original order, so none is lost and they go first.
    pub fn push_front_all(&mut self, prompts: Vec<String>) {
        for prompt in prompts.into_iter().rev() {
            self.items.push_front(prompt);
        }
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn is_held(&self) -> bool {
        self.held
    }

    pub fn iter(&self) -> impl Iterator<Item = &String> {
        self.items.iter()
    }

    /// The turn ended: a normal end releases the queue, a cancelled or failed one holds it
    /// (when there is anything in it).
    pub fn turn_ended(&mut self, normally: bool) {
        self.held = !normally && !self.items.is_empty();
    }

    /// Let the queue go on after a held turn.
    pub fn release(&mut self) {
        self.held = false;
    }

    /// The prompt to send next: the oldest one, unless a turn is running or the queue is held.
    pub fn next(&mut self, turn_running: bool) -> Option<String> {
        if turn_running || self.held {
            return None;
        }
        self.items.pop_front()
    }

    /// Take the newest prompt back to edit it. It leaves the queue; the rest stays held if
    /// it was.
    pub fn recall(&mut self) -> Option<String> {
        let prompt = self.items.pop_back();
        if self.items.is_empty() {
            self.held = false;
        }
        prompt
    }

    /// Drop everything; returns how many prompts were dropped.
    pub fn clear(&mut self) -> usize {
        self.held = false;
        let dropped = self.items.len();
        self.items.clear();
        dropped
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn queue(prompts: &[&str]) -> PromptQueue {
        let mut q = PromptQueue::default();
        prompts.iter().for_each(|p| q.push(p.to_string()));
        q
    }

    #[test]
    fn prompts_are_sent_one_at_a_time_in_order_after_the_turn() {
        let mut q = queue(&["first", "second"]);
        assert_eq!(q.next(true), None, "not while a turn runs");
        q.turn_ended(true);
        assert_eq!(q.next(false).as_deref(), Some("first"));
        assert_eq!(q.next(true), None, "the next waits for that turn");
        assert_eq!(q.next(false).as_deref(), Some("second"));
        assert_eq!(q.next(false), None);
    }

    #[test]
    fn a_cancelled_or_failed_turn_holds_the_queue() {
        let mut q = queue(&["first", "second"]);
        q.turn_ended(false);
        assert!(q.is_held());
        assert_eq!(q.next(false), None);
        assert_eq!(q.len(), 2, "still visible");

        q.release();
        assert_eq!(q.next(false).as_deref(), Some("first"));
    }

    #[test]
    fn an_empty_queue_is_never_held() {
        let mut q = PromptQueue::default();
        q.turn_ended(false);
        assert!(!q.is_held());
    }

    #[test]
    fn recalling_takes_the_newest_and_clearing_drops_all() {
        let mut q = queue(&["a", "b", "c"]);
        q.turn_ended(false);
        assert_eq!(q.recall().as_deref(), Some("c"));
        assert!(q.is_held(), "the rest stays held");
        assert_eq!(q.recall().as_deref(), Some("b"));
        assert_eq!(q.recall().as_deref(), Some("a"));
        assert!(!q.is_held(), "nothing left to hold");
        assert_eq!(q.recall(), None);

        let mut q = queue(&["a", "b"]);
        q.turn_ended(false);
        assert_eq!(q.clear(), 2);
        assert!(q.is_empty() && !q.is_held());
    }

    #[test]
    fn prompts_that_missed_the_turn_go_first_in_their_order() {
        let mut q = queue(&["later"]);
        q.push_front_all(vec!["s1".into(), "s2".into()]);
        q.turn_ended(true);
        assert_eq!(q.next(false).as_deref(), Some("s1"));
        assert_eq!(q.next(false).as_deref(), Some("s2"));
        assert_eq!(q.next(false).as_deref(), Some("later"));
    }

    #[test]
    fn a_normal_end_releases_a_held_queue() {
        let mut q = queue(&["a"]);
        q.turn_ended(false);
        q.turn_ended(true);
        assert!(!q.is_held());
    }
}
