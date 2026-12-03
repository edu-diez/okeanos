//! Steering (M45): messages the user sends to a turn that is already running.
//!
//! The sender (TUI composer, RPC `steer`) and the [`ReactLoop`](super::ReactLoop) share one
//! [`SteerInbox`]. It accepts messages only while a turn runs, so a message sent at the wrong
//! moment is refused instead of leaking into the next turn. The loop takes messages between
//! iterations only, which keeps tool calls and their results together.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use thiserror::Error;

/// Most steering messages that can wait for the loop to pick them up.
pub const MAX_PENDING: usize = 5;

/// Why a steering message was not accepted.
#[derive(Debug, Clone, Copy, Error, PartialEq, Eq)]
pub enum SteerError {
    #[error("the steering message is empty")]
    Empty,
    #[error("no turn is running; send a normal prompt instead")]
    NotRunning,
    #[error("too many steering messages are waiting for the agent")]
    Full,
}

#[derive(Debug, Default)]
struct State {
    open: bool,
    pending: VecDeque<String>,
}

/// Shared inbox for steering messages. Cheap to clone; every clone is the same inbox.
#[derive(Debug, Clone, Default)]
pub struct SteerInbox {
    state: Arc<Mutex<State>>,
}

impl SteerInbox {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Hand a message to the running turn. It is delivered at the next iteration boundary,
    /// after the model call or tool calls in progress finish.
    pub fn send(&self, text: &str) -> Result<(), SteerError> {
        let text = text.trim();
        if text.is_empty() {
            return Err(SteerError::Empty);
        }
        let mut state = self.lock();
        if !state.open {
            return Err(SteerError::NotRunning);
        }
        if state.pending.len() >= MAX_PENDING {
            return Err(SteerError::Full);
        }
        state.pending.push_back(text.to_string());
        Ok(())
    }

    /// Messages waiting for the loop, oldest first.
    pub fn pending(&self) -> Vec<String> {
        self.lock().pending.iter().cloned().collect()
    }

    /// Whether a message waits for the loop.
    pub fn has_pending(&self) -> bool {
        !self.lock().pending.is_empty()
    }

    /// Whether a turn is running and the inbox accepts messages.
    pub fn is_open(&self) -> bool {
        self.lock().open
    }

    /// Messages the turn ended without delivering (it finished, failed or was cancelled
    /// first). The caller decides what to do with them; they are not delivered later.
    pub fn take_unsent(&self) -> Vec<String> {
        self.lock().pending.drain(..).collect()
    }

    /// A turn starts: accept messages, dropping anything left over from before.
    pub(crate) fn open(&self) {
        let mut state = self.lock();
        state.pending.clear();
        state.open = true;
    }

    /// Open the inbox without a loop (tests of senders).
    #[doc(hidden)]
    pub fn open_for_test(&self) {
        self.open();
    }

    /// The turn ended: stop accepting. Undelivered messages stay for [`take_unsent`](Self::take_unsent).
    pub(crate) fn close(&self) {
        self.lock().open = false;
    }

    /// The oldest waiting message, left in the inbox until [`pop`](Self::pop) so that
    /// watchers never see it neither waiting nor delivered.
    pub(crate) fn front(&self) -> Option<String> {
        self.lock().pending.front().cloned()
    }

    /// Drop the oldest waiting message (it was delivered or refused).
    pub(crate) fn pop(&self) {
        self.lock().pending.pop_front();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_running_turn_accepts_messages() {
        let inbox = SteerInbox::default();
        assert_eq!(inbox.send("hi"), Err(SteerError::NotRunning));
        inbox.open();
        assert_eq!(inbox.send("  change course \n"), Ok(()));
        assert_eq!(inbox.pending(), vec!["change course".to_string()]);
        inbox.close();
        assert_eq!(inbox.send("late"), Err(SteerError::NotRunning));
        assert!(!inbox.is_open());
    }

    #[test]
    fn empty_messages_are_refused_and_the_inbox_is_bounded() {
        let inbox = SteerInbox::default();
        inbox.open();
        assert_eq!(inbox.send(" \n\t"), Err(SteerError::Empty));
        for i in 0..MAX_PENDING {
            inbox.send(&format!("m{i}")).unwrap();
        }
        assert_eq!(inbox.send("one too many"), Err(SteerError::Full));
        assert_eq!(inbox.pending().len(), MAX_PENDING);
    }

    #[test]
    fn messages_stay_visible_until_popped_and_leave_oldest_first() {
        let inbox = SteerInbox::default();
        inbox.open();
        inbox.send("a").unwrap();
        inbox.send("b").unwrap();
        assert_eq!(inbox.front().as_deref(), Some("a"));
        assert_eq!(inbox.pending().len(), 2, "peeking takes nothing");
        inbox.pop();
        assert_eq!(inbox.front().as_deref(), Some("b"));
        inbox.pop();
        assert_eq!(inbox.front(), None);
        assert!(!inbox.has_pending());
    }

    #[test]
    fn undelivered_messages_survive_the_close_once_and_a_new_turn_starts_clean() {
        let inbox = SteerInbox::default();
        inbox.open();
        inbox.send("late one").unwrap();
        inbox.close();
        assert_eq!(inbox.take_unsent(), vec!["late one".to_string()]);
        assert!(inbox.take_unsent().is_empty());

        inbox.open();
        inbox.send("stale").unwrap();
        inbox.close();
        inbox.open();
        assert!(inbox.pending().is_empty(), "a new turn drops leftovers");
    }

    #[test]
    fn clones_share_one_inbox() {
        let inbox = SteerInbox::default();
        let other = inbox.clone();
        inbox.open();
        other.send("x").unwrap();
        assert_eq!(inbox.pending(), vec!["x".to_string()]);
    }
}
