//! What a new program on the same terminal does not inherit.

use super::{ObserverDispatchBatch, Terminal};

impl Terminal {
    /// End what the previous program left unfinished: an open escape or
    /// string sequence, a cut character, and a synchronized update, whose
    /// held output is shown. The screen, scrollback and modes stay. Returns
    /// whether held output was shown, and the events to deliver once no lock
    /// is held.
    pub(crate) fn end_unfinished_input(&mut self) -> (bool, ObserverDispatchBatch) {
        let held = !self.synchronized_update_buffer().is_empty();
        let batch = self.release_update_deferred();
        self.resume_unfinished_input(&[]);
        (held, batch)
    }
}
