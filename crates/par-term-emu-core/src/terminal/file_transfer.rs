//! File transfer support for terminal-based file transfer protocols
//!
//! Provides types and a manager for tracking file downloads and uploads
//! initiated through terminal escape sequences (e.g., OSC 1337 for iTerm2
//! inline images, OSC 52 clipboard, or custom file transfer protocols).
//!
//! The `FileTransferManager` maintains active transfers in progress and a
//! bounded ring buffer of completed transfers for later retrieval.

use std::collections::hash_map::Entry;
use std::collections::HashMap;
use std::sync::Arc;

use crate::graphics::budget::{BudgetStore, OutputMemoryBudget};
use crate::text_utils::unix_millis;

/// Unique file transfer identifier
pub type TransferId = u64;

/// Direction of a file transfer
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferDirection {
    /// Terminal is receiving data (e.g., file download, inline image)
    Download,
    /// Terminal is sending data (e.g., file upload)
    Upload,
}

/// Current status of a file transfer
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransferStatus {
    /// Transfer has been created but no data received yet
    Pending,
    /// Transfer is actively receiving/sending data
    InProgress {
        /// Number of bytes transferred so far
        bytes_transferred: usize,
        /// Total expected size, if known
        total_bytes: Option<usize>,
    },
    /// Transfer completed successfully
    Completed,
    /// Transfer failed with an error message
    Failed(String),
    /// Transfer was cancelled by the user or system
    Cancelled,
}

/// A single file transfer operation
#[derive(Debug, Clone)]
pub struct FileTransfer {
    /// Unique transfer identifier
    pub id: TransferId,
    /// Whether this is a download or upload
    pub direction: TransferDirection,
    /// Name of the file being transferred
    pub filename: String,
    /// Current transfer status
    pub status: TransferStatus,
    /// Accumulated file data
    pub data: Vec<u8>,
    /// Protocol-specific parameters (e.g., content-type, encoding)
    pub params: HashMap<String, String>,
    /// Timestamp when the transfer was started (unix millis)
    pub started_at: u64,
    /// Timestamp when the transfer completed/failed/cancelled (unix millis)
    pub completed_at: Option<u64>,
}

/// A lightweight, payload-free snapshot of one file transfer (SEC-010).
///
/// Carries exactly the fields a frontend polls for — identity, filename,
/// direction, status, byte counts, and timestamps — and never the
/// accumulated `data` payload or the protocol `params`, so polling costs
/// nothing proportional to payload size. Compare with [`FileTransfer`],
/// whose clone copies the whole payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileTransferSummary {
    /// Unique transfer identifier
    pub id: TransferId,
    /// Whether this is a download or upload
    pub direction: TransferDirection,
    /// Name of the file being transferred
    pub filename: String,
    /// Current transfer status
    pub status: TransferStatus,
    /// Bytes transferred so far. For an `InProgress` transfer this comes
    /// from the status counters; otherwise it is the retained payload
    /// length (an `O(1)` length read, not a copy).
    pub bytes_transferred: usize,
    /// Total expected size, when known
    pub total_bytes: Option<usize>,
    /// Timestamp when the transfer was started (unix millis)
    pub started_at: u64,
    /// Timestamp when the transfer completed/failed/cancelled (unix millis)
    pub completed_at: Option<u64>,
}

/// Payload-free summaries of the active transfers and the completed ring.
///
/// Active summaries are sorted by transfer id so the order is stable
/// across polls; completed summaries keep ring order (oldest first).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TransferSummaries {
    /// Transfers currently in progress
    pub active: Vec<FileTransferSummary>,
    /// Completed, failed, or cancelled transfers (bounded ring)
    pub completed: Vec<FileTransferSummary>,
}

impl From<&FileTransfer> for FileTransferSummary {
    fn from(transfer: &FileTransfer) -> Self {
        let (bytes_transferred, total_bytes) = match &transfer.status {
            TransferStatus::InProgress {
                bytes_transferred,
                total_bytes,
            } => (*bytes_transferred, *total_bytes),
            _ => (transfer.data.len(), None),
        };
        Self {
            id: transfer.id,
            direction: transfer.direction,
            filename: transfer.filename.clone(),
            status: transfer.status.clone(),
            bytes_transferred,
            total_bytes,
            started_at: transfer.started_at,
            completed_at: transfer.completed_at,
        }
    }
}

/// Byte that tells the program an upload was refused (Ctrl-C).
pub const UPLOAD_CANCEL: u8 = 0x03;

/// The iTerm2 answer to an upload request: `ok\n`, base64(`data`), `\n\n`.
pub fn upload_response(data: &[u8]) -> Vec<u8> {
    use base64::Engine;
    let encoded = base64::engine::general_purpose::STANDARD.encode(data);
    format!("ok\n{encoded}\n\n").into_bytes()
}

/// Manages active and completed file transfers
///
/// Active transfers are tracked by ID in a `HashMap`. Completed transfers
/// are stored in a bounded ring buffer so that frontends can poll for finished
/// results without unbounded memory growth. The newest 32 are always kept.
/// Older ones stay too while the ring holds at most 2048 entries and at most
/// 16 MiB of data, filenames and params; past that the oldest are evicted,
/// without an event.
#[derive(Debug)]
pub struct FileTransferManager {
    /// Currently in-progress transfers
    active_transfers: HashMap<TransferId, FileTransfer>,
    /// Ring buffer of completed/failed/cancelled transfers
    completed_transfers: Vec<FileTransfer>,
    /// Running [`ring_cost`] sum of the completed ring
    completed_cost: usize,
    /// Running `data` length sum of the completed ring
    completed_data_bytes: usize,
    /// Next transfer ID to assign
    next_id: TransferId,
    /// Maximum allowed transfer size in bytes (default 50 MB)
    max_transfer_size: usize,
    /// Maximum number of simultaneously active transfers
    max_active: usize,
    /// Shared aggregate untrusted-output budget (ENH-062). `None` keeps the
    /// per-manager caps as the only gates; when set, `append_data` also
    /// refuses growth that would exceed the aggregate total, and the
    /// manager reconciles its slice of the budget after mutations.
    shared_budget: Option<Arc<OutputMemoryBudget>>,
}

/// Default maximum transfer size: 50 MB
/// cap: Bytes accepted for one file-transfer payload.
pub(crate) const DEFAULT_MAX_TRANSFER_SIZE: usize = 50 * 1024 * 1024;

/// Newest completed transfers that are kept whatever their size
/// cap: Newest completed transfers kept whatever their size.
const DEFAULT_MIN_COMPLETED: usize = 32;

/// Most completed transfers retained. One 64 KiB PTY read cannot complete
/// this many, so a host that takes them after each feed loses none.
/// cap: Completed transfers retained from client file-transfer requests.
const MAX_COMPLETED: usize = 2048;

/// Size past which only the newest [`DEFAULT_MIN_COMPLETED`] are retained
/// cap: Bytes of completed transfers retained beyond the newest 32.
const MAX_COMPLETED_BYTES: usize = 16 * 1024 * 1024;

/// What one completed entry counts toward [`MAX_COMPLETED_BYTES`].
fn ring_cost(transfer: &FileTransfer) -> usize {
    let params: usize = transfer.params.iter().map(|(k, v)| k.len() + v.len()).sum();
    transfer.data.len() + transfer.filename.len() + params
}

/// Default maximum number of concurrently active transfers
/// cap: Concurrent in-progress downloads from client file-transfer requests.
pub(crate) const DEFAULT_MAX_ACTIVE_TRANSFERS: usize = 8;

impl Default for FileTransferManager {
    fn default() -> Self {
        Self {
            active_transfers: HashMap::new(),
            completed_transfers: Vec::new(),
            completed_cost: 0,
            completed_data_bytes: 0,
            next_id: 1,
            max_transfer_size: DEFAULT_MAX_TRANSFER_SIZE,
            max_active: DEFAULT_MAX_ACTIVE_TRANSFERS,
            shared_budget: None,
        }
    }
}

impl FileTransferManager {
    /// Create a new `FileTransferManager` with default settings
    pub fn new() -> Self {
        Self::default()
    }

    /// Attach the shared aggregate untrusted-output budget (ENH-062).
    ///
    /// When set, `append_data` refuses growth that would exceed the
    /// aggregate total, and the manager reconciles its slice of the budget
    /// to [`retained_bytes`](Self::retained_bytes) after mutations.
    pub fn set_shared_budget(&mut self, budget: Arc<OutputMemoryBudget>) {
        self.shared_budget = Some(budget);
    }

    /// Total payload bytes retained: every active transfer's accumulated
    /// `data` plus the completed ring's retained results. This is the
    /// manager's slice of the shared aggregate budget.
    pub fn retained_bytes(&self) -> usize {
        self.active_transfers
            .values()
            .map(|t| t.data.len())
            .sum::<usize>()
            .saturating_add(self.completed_data_bytes)
    }

    /// Reconcile the shared budget's transfer slice after a mutation.
    fn sync_budget(&self) {
        if let Some(budget) = &self.shared_budget {
            let after = self.retained_bytes();
            let current = budget.transfer_bytes();
            if after > current {
                budget.try_reserve(BudgetStore::FileTransfer, after - current);
            } else if after < current {
                budget.release(BudgetStore::FileTransfer, current - after);
            }
        }
    }

    /// Start a new download transfer
    ///
    /// Returns the assigned `TransferId` for tracking the transfer.
    pub fn start_download(
        &mut self,
        filename: String,
        total_bytes: Option<usize>,
        params: HashMap<String, String>,
    ) -> TransferId {
        // Admission cap: a transfer orphaned by a client restart (buffer
        // replaced without completion) is unreachable from any later append,
        // so the active set must stay bounded at entry.
        if self.active_transfers.len() >= self.max_active {
            let oldest = self
                .active_transfers
                .iter()
                .min_by_key(|(&id, t)| (t.started_at, id))
                .map(|(&id, _)| id);
            if let Some(oldest_id) = oldest {
                if let Some(mut transfer) = self.active_transfers.remove(&oldest_id) {
                    transfer.status =
                        TransferStatus::Failed("superseded by new transfer (active cap)".into());
                    transfer.completed_at = Some(unix_millis());
                    self.push_completed(transfer);
                }
            }
        }

        let id = self.next_id;
        self.next_id += 1;

        let status = if total_bytes.is_some() {
            TransferStatus::InProgress {
                bytes_transferred: 0,
                total_bytes,
            }
        } else {
            TransferStatus::Pending
        };

        let transfer = FileTransfer {
            id,
            direction: TransferDirection::Download,
            filename,
            status,
            data: Vec::new(),
            params,
            started_at: unix_millis(),
            completed_at: None,
        };

        self.active_transfers.insert(id, transfer);
        self.sync_budget();
        id
    }

    /// Append data to an active transfer
    ///
    /// Returns `Ok(())` on success, or `Err(String)` if the transfer is not found,
    /// not in a valid state for appending, or would exceed the maximum transfer size.
    pub fn append_data(&mut self, id: TransferId, data: &[u8]) -> Result<(), String> {
        let Entry::Occupied(entry) = self.active_transfers.entry(id) else {
            return Err(format!("transfer {id} not found"));
        };

        let new_size = entry.get().data.len() + data.len();
        if new_size > self.max_transfer_size {
            // Fail the transfer on size limit violation and move it to completed
            let mut transfer = entry.remove();
            transfer.status = TransferStatus::Failed(format!(
                "transfer exceeds maximum size of {} bytes",
                self.max_transfer_size
            ));
            transfer.completed_at = Some(unix_millis());
            self.push_completed(transfer);
            return Err(format!(
                "transfer {id} exceeds maximum size of {} bytes",
                self.max_transfer_size
            ));
        }

        // Aggregate gate (ENH-062): refuse growth that would push the
        // shared untrusted-output budget over its total.
        if let Some(budget) = self.shared_budget.clone() {
            if !budget.admits(data.len()) {
                let total = budget.total();
                let mut transfer = entry.remove();
                transfer.status =
                    TransferStatus::Failed("aggregate output memory budget exceeded".to_string());
                transfer.completed_at = Some(unix_millis());
                self.push_completed(transfer);
                return Err(format!(
                    "transfer {id} exceeds the aggregate output memory budget of {total} bytes",
                ));
            }
        }

        let transfer = entry.into_mut();
        transfer.data.extend_from_slice(data);

        // Update status to InProgress with current byte count
        let bytes_transferred = transfer.data.len();
        let total_bytes = match &transfer.status {
            TransferStatus::InProgress { total_bytes, .. } => *total_bytes,
            TransferStatus::Pending => None,
            _ => {
                return Err(format!(
                    "transfer {id} is not in a valid state for appending data"
                ));
            }
        };

        transfer.status = TransferStatus::InProgress {
            bytes_transferred,
            total_bytes,
        };

        self.sync_budget();
        Ok(())
    }

    /// Mark a transfer as completed
    ///
    /// Moves the transfer from active to the completed ring buffer.
    /// Returns `Err(String)` if the transfer is not found.
    pub fn complete_transfer(&mut self, id: TransferId) -> Result<(), String> {
        let mut transfer = self
            .active_transfers
            .remove(&id)
            .ok_or_else(|| format!("transfer {id} not found"))?;

        transfer.status = TransferStatus::Completed;
        transfer.completed_at = Some(unix_millis());
        self.push_completed(transfer);
        Ok(())
    }

    /// Mark a transfer as failed with an error message
    ///
    /// Moves the transfer from active to the completed ring buffer.
    /// Returns `Err(String)` if the transfer is not found.
    pub fn fail_transfer(&mut self, id: TransferId, reason: String) -> Result<(), String> {
        let mut transfer = self
            .active_transfers
            .remove(&id)
            .ok_or_else(|| format!("transfer {id} not found"))?;

        transfer.status = TransferStatus::Failed(reason);
        transfer.completed_at = Some(unix_millis());
        self.push_completed(transfer);
        Ok(())
    }

    /// Cancel a transfer
    ///
    /// Moves the transfer from active to the completed ring buffer.
    /// Returns `Err(String)` if the transfer is not found.
    pub fn cancel_transfer(&mut self, id: TransferId) -> Result<(), String> {
        let mut transfer = self
            .active_transfers
            .remove(&id)
            .ok_or_else(|| format!("transfer {id} not found"))?;

        transfer.status = TransferStatus::Cancelled;
        transfer.completed_at = Some(unix_millis());
        self.push_completed(transfer);
        Ok(())
    }

    /// Get a reference to an active transfer by ID
    pub fn get_transfer(&self, id: TransferId) -> Option<&FileTransfer> {
        self.active_transfers.get(&id)
    }

    /// Get a list of all active transfers
    pub fn active_transfers(&self) -> Vec<&FileTransfer> {
        self.active_transfers.values().collect()
    }

    /// Get a reference to the completed transfers ring buffer
    pub fn completed_transfers(&self) -> &[FileTransfer] {
        &self.completed_transfers
    }

    /// Payload-free summaries of every active transfer and the completed
    /// ring. See [`FileTransferSummary`] for what the summaries carry and
    /// [`TransferSummaries`] for the ordering contracts.
    pub fn transfer_summaries(&self) -> TransferSummaries {
        let mut active: Vec<FileTransferSummary> = self
            .active_transfers
            .values()
            .map(FileTransferSummary::from)
            .collect();
        active.sort_by_key(|summary| summary.id);
        TransferSummaries {
            active,
            completed: self
                .completed_transfers
                .iter()
                .map(FileTransferSummary::from)
                .collect(),
        }
    }

    /// Take a completed transfer by ID, removing it from the completed buffer
    ///
    /// Returns `None` if no completed transfer with the given ID exists.
    pub fn take_completed_transfer(&mut self, id: TransferId) -> Option<FileTransfer> {
        let taken = if let Some(pos) = self.completed_transfers.iter().position(|t| t.id == id) {
            Some(self.completed_transfers.remove(pos))
        } else {
            None
        };
        if let Some(transfer) = &taken {
            self.completed_cost -= ring_cost(transfer);
            self.completed_data_bytes -= transfer.data.len();
            self.sync_budget();
        }
        taken
    }

    /// Get the current maximum transfer size in bytes
    pub fn max_transfer_size(&self) -> usize {
        self.max_transfer_size
    }

    /// Set the maximum transfer size in bytes
    pub fn set_max_transfer_size(&mut self, size: usize) {
        self.max_transfer_size = size;
    }

    /// Push a transfer onto the completed ring buffer, evicting the oldest
    /// ones that no longer fit.
    fn push_completed(&mut self, transfer: FileTransfer) {
        self.completed_cost += ring_cost(&transfer);
        self.completed_data_bytes += transfer.data.len();
        self.completed_transfers.push(transfer);

        let mut evict = 0;
        let mut len = self.completed_transfers.len();
        while len > DEFAULT_MIN_COMPLETED
            && (len > MAX_COMPLETED || self.completed_cost > MAX_COMPLETED_BYTES)
        {
            let oldest = &self.completed_transfers[evict];
            self.completed_cost -= ring_cost(oldest);
            self.completed_data_bytes -= oldest.data.len();
            evict += 1;
            len -= 1;
        }
        self.completed_transfers.drain(..evict);
        self.sync_budget();
    }
}

use crate::terminal::Terminal;

impl Terminal {
    // === File Transfer Methods ===

    /// Get a list of all active file transfers
    pub fn get_active_transfers(&self) -> Vec<FileTransfer> {
        self.graphics
            .file_transfer_manager
            .active_transfers()
            .into_iter()
            .cloned()
            .collect()
    }

    /// Get a list of all completed file transfers
    pub fn get_completed_transfers(&self) -> Vec<FileTransfer> {
        self.graphics
            .file_transfer_manager
            .completed_transfers()
            .to_vec()
    }

    /// Payload-free summaries of every file transfer, active and completed
    /// (SEC-010). Clones no payload bytes: each [`FileTransferSummary`]
    /// carries identity, filename, direction, status, byte counts, and
    /// timestamps, so a frontend can poll at any rate without paying a
    /// payload copy per poll — take a payload only when a consumer needs
    /// it, via [`Terminal::take_completed_transfer`]. Callable through a
    /// read guard (it takes `&self` only).
    pub fn transfer_summaries(&self) -> TransferSummaries {
        self.graphics.file_transfer_manager.transfer_summaries()
    }

    /// Get a specific transfer by ID (active or completed)
    pub fn get_transfer(&self, id: TransferId) -> Option<FileTransfer> {
        self.graphics
            .file_transfer_manager
            .get_transfer(id)
            .cloned()
            .or_else(|| {
                self.graphics
                    .file_transfer_manager
                    .completed_transfers()
                    .iter()
                    .find(|t| t.id == id)
                    .cloned()
            })
    }

    /// A finished transfer by ID (completed, failed or cancelled), borrowed,
    /// so that reading its size copies no payload.
    pub fn completed_transfer(&self, id: TransferId) -> Option<&FileTransfer> {
        self.graphics
            .file_transfer_manager
            .completed_transfers()
            .iter()
            .find(|t| t.id == id)
    }

    /// Take a completed transfer by ID, removing it from the manager
    pub fn take_completed_transfer(&mut self, id: TransferId) -> Option<FileTransfer> {
        self.graphics
            .file_transfer_manager
            .take_completed_transfer(id)
    }

    /// Cancel an active file transfer
    pub fn cancel_file_transfer(&mut self, id: TransferId) -> bool {
        self.graphics
            .file_transfer_manager
            .cancel_transfer(id)
            .is_ok()
    }

    /// Send data for an active upload
    ///
    /// Writes the iTerm2-compatible upload response to the response buffer:
    /// `ok\n` + base64(data) + `\n\n`
    pub fn send_upload_data(&mut self, data: &[u8]) {
        self.response_buffer
            .extend_from_slice(&upload_response(data));
    }

    /// Cancel the current upload
    ///
    /// Writes Ctrl-C (0x03) to the response buffer to signal upload cancellation
    pub fn cancel_upload(&mut self) {
        self.response_buffer.push(UPLOAD_CANCEL);
    }

    /// Set the maximum allowed transfer size in bytes
    ///
    /// Host configuration: survives RIS (`ESC c`) (ARC-100).
    pub fn set_max_transfer_size(&mut self, size: usize) {
        self.host.max_transfer_size = size;
        self.graphics
            .file_transfer_manager
            .set_max_transfer_size(size);
    }

    /// Get the maximum allowed transfer size in bytes
    pub fn get_max_transfer_size(&self) -> usize {
        self.graphics.file_transfer_manager.max_transfer_size()
    }

    /// Fuzzing-only oracle accessor (ENH-064): the live SEC-001 caps —
    /// per-transfer size, active count, completed ring length — plus the
    /// retained bytes of the inline multipart buffer (params + accumulated
    /// base64 chunks), which lives outside `FileTransferManager` in the same
    /// state machine. The `iterm_transfer` cargo-fuzz target pins its
    /// invariant assertions to these values instead of hard-coded caps.
    /// Hidden from docs; exists only under `--cfg fuzzing` (cargo-fuzz builds).
    #[cfg(fuzzing)]
    #[doc(hidden)]
    pub fn fuzz_file_transfer_caps(&self) -> (usize, usize, usize, usize) {
        let buffer_bytes = match &self.graphics.iterm_multipart_buffer {
            Some(state) => {
                let params_bytes: usize = state.params.iter().map(|(k, v)| k.len() + v.len()).sum();
                let chunks_bytes: usize = state.chunks.iter().map(|c| c.len()).sum();
                params_bytes + chunks_bytes
            }
            None => 0,
        };
        (
            self.graphics.file_transfer_manager.max_transfer_size,
            self.graphics.file_transfer_manager.max_active,
            MAX_COMPLETED,
            buffer_bytes,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_start_download() {
        let mut mgr = FileTransferManager::new();
        let id = mgr.start_download("test.txt".into(), Some(1024), HashMap::new());

        assert_eq!(id, 1);
        let transfer = mgr.get_transfer(id).unwrap();
        assert_eq!(transfer.filename, "test.txt");
        assert_eq!(transfer.direction, TransferDirection::Download);
        assert_eq!(
            transfer.status,
            TransferStatus::InProgress {
                bytes_transferred: 0,
                total_bytes: Some(1024),
            }
        );
        assert!(transfer.data.is_empty());
        assert!(transfer.started_at > 0);
        assert!(transfer.completed_at.is_none());

        // Second download gets incremented ID
        let id2 = mgr.start_download("other.bin".into(), None, HashMap::new());
        assert_eq!(id2, 2);
        let transfer2 = mgr.get_transfer(id2).unwrap();
        assert_eq!(transfer2.status, TransferStatus::Pending);
    }

    /// SEC-010: polling summaries costs nothing proportional to payload
    /// size. A 50 MB transfer and a 1-byte transfer with identical
    /// metadata produce same-sized summaries whose identity, filename,
    /// direction, and status shape match, with byte counts read from the
    /// status counters (an O(1) length read on completion) — never by
    /// copying the payload. Callable through a read guard (`&self`).
    #[test]
    fn transfer_summaries_exclude_the_payload() {
        let mut term = Terminal::new(80, 24);
        let mgr = &mut term.graphics.file_transfer_manager;
        mgr.set_max_transfer_size(64 * 1024 * 1024);
        let big = mgr.start_download("same.bin".into(), None, HashMap::new());
        mgr.append_data(big, &vec![b'x'; 50 * 1024 * 1024]).unwrap();
        let small = mgr.start_download("same.bin".into(), None, HashMap::new());
        mgr.append_data(small, b"z").unwrap();
        let third = mgr.start_download("same.bin".into(), None, HashMap::new());

        // Criterion 2: the accessor takes &self, so it runs under a read
        // guard — call it through parking_lot's read half to pin that.
        let term = std::sync::Arc::new(parking_lot::RwLock::new(term));
        let summaries = term.read().transfer_summaries();

        // Active summaries are sorted by id regardless of HashMap order.
        let ids: Vec<TransferId> = summaries.active.iter().map(|s| s.id).collect();
        assert_eq!(ids, vec![big, small, third]);

        let big_s = summaries
            .active
            .iter()
            .find(|s| s.id == big)
            .expect("the 50 MB transfer is summarized");
        let small_s = summaries
            .active
            .iter()
            .find(|s| s.id == small)
            .expect("the 1-byte transfer is summarized");
        assert_eq!(big_s.filename, "same.bin");
        assert_eq!(small_s.filename, "same.bin");
        assert_eq!(big_s.direction, TransferDirection::Download);
        assert_eq!(big_s.bytes_transferred, 50 * 1024 * 1024);
        assert_eq!(small_s.bytes_transferred, 1);
        assert_eq!(small_s.total_bytes, None);
        assert!(small_s.completed_at.is_none());
        // The summary's own footprint is payload-independent: same struct,
        // same inline size, no payload bytes cloned into it.
        assert_eq!(
            std::mem::size_of_val(big_s),
            std::mem::size_of_val(small_s),
            "summaries carry no payload-proportional storage"
        );
        // The payload stays reachable only through the payload-bearing
        // accessors: the active transfer itself still holds 50 MB.
        let term = term.read();
        assert_eq!(
            term.graphics
                .file_transfer_manager
                .get_transfer(big)
                .unwrap()
                .data
                .len(),
            50 * 1024 * 1024
        );
    }

    /// The completed ring is summarized with the retained byte count (an
    /// O(1) length read, not a payload copy) and the completion timestamp.
    #[test]
    fn transfer_summaries_cover_the_completed_ring() {
        let mut mgr = FileTransferManager::new();
        let id = mgr.start_download("done.bin".into(), Some(5), HashMap::new());
        mgr.append_data(id, b"hello").unwrap();
        mgr.complete_transfer(id).unwrap();

        let summaries = mgr.transfer_summaries();
        assert!(summaries.active.is_empty());
        assert_eq!(summaries.completed.len(), 1);
        let summary = &summaries.completed[0];
        assert_eq!(summary.id, id);
        assert_eq!(summary.filename, "done.bin");
        assert_eq!(summary.status, TransferStatus::Completed);
        assert_eq!(summary.bytes_transferred, 5);
        assert_eq!(summary.total_bytes, None);
        assert!(summary.completed_at.is_some());
    }

    #[test]
    fn test_append_data_and_complete() {
        let mut mgr = FileTransferManager::new();
        let id = mgr.start_download("data.bin".into(), Some(10), HashMap::new());

        mgr.append_data(id, b"hello").unwrap();
        let transfer = mgr.get_transfer(id).unwrap();
        assert_eq!(transfer.data, b"hello");
        assert_eq!(
            transfer.status,
            TransferStatus::InProgress {
                bytes_transferred: 5,
                total_bytes: Some(10),
            }
        );

        mgr.append_data(id, b"world").unwrap();
        let transfer = mgr.get_transfer(id).unwrap();
        assert_eq!(transfer.data, b"helloworld");
        assert_eq!(
            transfer.status,
            TransferStatus::InProgress {
                bytes_transferred: 10,
                total_bytes: Some(10),
            }
        );

        mgr.complete_transfer(id).unwrap();
        assert!(mgr.get_transfer(id).is_none());
        assert_eq!(mgr.completed_transfers().len(), 1);
        let completed = &mgr.completed_transfers()[0];
        assert_eq!(completed.id, id);
        assert_eq!(completed.status, TransferStatus::Completed);
        assert!(completed.completed_at.is_some());
        assert_eq!(completed.data, b"helloworld");
    }

    #[test]
    fn test_size_limit_enforcement() {
        let mut mgr = FileTransferManager::new();
        mgr.set_max_transfer_size(10);
        assert_eq!(mgr.max_transfer_size(), 10);

        let id = mgr.start_download("big.bin".into(), None, HashMap::new());

        // This fits
        mgr.append_data(id, b"12345").unwrap();

        // This exceeds the limit (5 + 6 = 11 > 10)
        let result = mgr.append_data(id, b"123456");
        assert!(result.is_err());

        // Transfer should have been moved to completed as failed
        assert!(mgr.get_transfer(id).is_none());
        assert_eq!(mgr.completed_transfers().len(), 1);
        match &mgr.completed_transfers()[0].status {
            TransferStatus::Failed(msg) => {
                assert!(msg.contains("maximum size"));
            }
            other => panic!("expected Failed status, got {other:?}"),
        }
    }

    #[test]
    fn test_cancel_transfer() {
        let mut mgr = FileTransferManager::new();
        let id = mgr.start_download("cancel_me.txt".into(), None, HashMap::new());

        mgr.append_data(id, b"partial").unwrap();
        mgr.cancel_transfer(id).unwrap();

        assert!(mgr.get_transfer(id).is_none());
        assert_eq!(mgr.completed_transfers().len(), 1);
        let transfer = &mgr.completed_transfers()[0];
        assert_eq!(transfer.status, TransferStatus::Cancelled);
        assert!(transfer.completed_at.is_some());
        assert_eq!(transfer.data, b"partial");
    }

    #[test]
    fn test_take_completed_transfer() {
        let mut mgr = FileTransferManager::new();
        let id = mgr.start_download("take_me.txt".into(), None, HashMap::new());
        mgr.complete_transfer(id).unwrap();

        assert_eq!(mgr.completed_transfers().len(), 1);

        let taken = mgr.take_completed_transfer(id);
        assert!(taken.is_some());
        let taken = taken.unwrap();
        assert_eq!(taken.id, id);
        assert_eq!(taken.filename, "take_me.txt");

        // Should be gone now
        assert!(mgr.completed_transfers().is_empty());
        assert!(mgr.take_completed_transfer(id).is_none());
    }

    /// Completes one download of `len` bytes and returns its id.
    fn finish(mgr: &mut FileTransferManager, name: &str, len: usize) -> TransferId {
        let id = mgr.start_download(name.into(), None, HashMap::new());
        mgr.append_data(id, &vec![b'x'; len]).unwrap();
        mgr.complete_transfer(id).unwrap();
        id
    }

    fn ring_ids(mgr: &FileTransferManager) -> Vec<TransferId> {
        mgr.completed_transfers().iter().map(|t| t.id).collect()
    }

    #[test]
    fn test_ring_buffer_eviction() {
        let mut mgr = FileTransferManager::new();
        // One feed can complete many small files before the host can take any.
        let ids: Vec<_> = (0..200).map(|_| finish(&mut mgr, "f", 10)).collect();
        assert_eq!(ring_ids(&mgr), ids);
    }

    #[test]
    fn completed_ring_keeps_the_newest_32_whatever_their_size() {
        let mut mgr = FileTransferManager::new();
        let ids: Vec<_> = (0..40)
            .map(|_| finish(&mut mgr, "big", 1024 * 1024))
            .collect();
        assert_eq!(ring_ids(&mgr), ids[8..]);
    }

    #[test]
    fn completed_ring_holds_at_most_2048_entries() {
        let mut mgr = FileTransferManager::new();
        let ids: Vec<_> = (0..2100).map(|_| finish(&mut mgr, "f", 1)).collect();
        assert_eq!(ring_ids(&mgr), ids[52..]);
    }

    #[test]
    fn completed_ring_older_entries_fit_in_16_mib_with_names_and_params() {
        const LIMIT: usize = 16 * 1024 * 1024;
        let each = 256 * 1024;
        let mut mgr = FileTransferManager::new();
        let ids: Vec<_> = (0..100).map(|_| finish(&mut mgr, "", each)).collect();
        assert_eq!(ring_ids(&mgr), ids[100 - LIMIT / each..]);

        // The name and the params count too.
        let mut mgr = FileTransferManager::new();
        for _ in 0..100 {
            let params = HashMap::from([("k".to_string(), "v".repeat(each / 2))]);
            let id = mgr.start_download("n".repeat(each / 2), None, params);
            mgr.complete_transfer(id).unwrap();
        }
        assert_eq!(ring_ids(&mgr).len(), LIMIT / (each + 1));
    }

    #[test]
    fn completed_ring_gives_the_shared_budget_back_on_evict_and_take() {
        let budget = Arc::new(OutputMemoryBudget::new(320 * 1024 * 1024));
        let mut mgr = FileTransferManager::new();
        mgr.set_shared_budget(budget.clone());
        let ids: Vec<_> = (0..100)
            .map(|_| finish(&mut mgr, "f", 256 * 1024))
            .collect();
        for &id in &ids {
            mgr.take_completed_transfer(id);
            let held: usize = mgr.completed_transfers().iter().map(|t| t.data.len()).sum();
            assert_eq!(budget.transfer_bytes(), held);
            assert_eq!(mgr.retained_bytes(), held);
        }
        assert_eq!(budget.transfer_bytes(), 0);
        // The ring is empty again, so the running total must be too.
        let ids: Vec<_> = (0..63).map(|_| finish(&mut mgr, "", 256 * 1024)).collect();
        assert_eq!(ring_ids(&mgr), ids);
    }

    #[test]
    fn test_active_transfer_cap_fails_oldest() {
        let mut mgr = FileTransferManager::new();

        let mut ids = Vec::new();
        for i in 0..DEFAULT_MAX_ACTIVE_TRANSFERS {
            ids.push(mgr.start_download(format!("file_{i}.txt"), None, HashMap::new()));
        }
        assert_eq!(mgr.active_transfers().len(), DEFAULT_MAX_ACTIVE_TRANSFERS);

        // The start past the cap must fail the oldest entry instead of
        // growing the active set.
        let overflow_id = mgr.start_download("overflow.txt".into(), None, HashMap::new());
        assert_eq!(
            mgr.active_transfers().len(),
            DEFAULT_MAX_ACTIVE_TRANSFERS,
            "active count must never exceed the cap"
        );
        assert!(mgr.get_transfer(ids[0]).is_none());
        assert!(mgr.get_transfer(overflow_id).is_some());

        let evicted = mgr
            .completed_transfers()
            .iter()
            .find(|t| t.id == ids[0])
            .expect("the failed-oldest transfer must land in the completed ring");
        assert!(matches!(
            &evicted.status,
            TransferStatus::Failed(msg) if msg == "superseded by new transfer (active cap)"
        ));
    }

    #[test]
    fn test_fail_transfer() {
        let mut mgr = FileTransferManager::new();
        let id = mgr.start_download("fail_me.txt".into(), Some(100), HashMap::new());

        mgr.append_data(id, b"some data").unwrap();
        mgr.fail_transfer(id, "network error".into()).unwrap();

        assert!(mgr.get_transfer(id).is_none());
        assert_eq!(mgr.completed_transfers().len(), 1);
        let transfer = &mgr.completed_transfers()[0];
        assert_eq!(
            transfer.status,
            TransferStatus::Failed("network error".into())
        );
        assert!(transfer.completed_at.is_some());
        assert_eq!(transfer.data, b"some data");

        // Failing a non-existent transfer should error
        let result = mgr.fail_transfer(999, "not found".into());
        assert!(result.is_err());
    }

    #[test]
    fn test_active_transfers_list() {
        let mut mgr = FileTransferManager::new();

        // No active transfers initially
        assert!(mgr.active_transfers().is_empty());

        let id1 = mgr.start_download("a.txt".into(), None, HashMap::new());
        let id2 = mgr.start_download("b.txt".into(), None, HashMap::new());
        let id3 = mgr.start_download("c.txt".into(), None, HashMap::new());

        let active = mgr.active_transfers();
        assert_eq!(active.len(), 3);

        // Complete one - should reduce active count
        mgr.complete_transfer(id2).unwrap();
        let active = mgr.active_transfers();
        assert_eq!(active.len(), 2);

        let active_ids: Vec<TransferId> = active.iter().map(|t| t.id).collect();
        assert!(active_ids.contains(&id1));
        assert!(!active_ids.contains(&id2));
        assert!(active_ids.contains(&id3));
    }

    #[test]
    fn test_append_to_nonexistent_transfer() {
        let mut mgr = FileTransferManager::new();
        let result = mgr.append_data(999, b"data");
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("not found"));
    }

    #[test]
    fn test_complete_nonexistent_transfer() {
        let mut mgr = FileTransferManager::new();
        let result = mgr.complete_transfer(999);
        assert!(result.is_err());
    }

    #[test]
    fn test_cancel_nonexistent_transfer() {
        let mut mgr = FileTransferManager::new();
        let result = mgr.cancel_transfer(999);
        assert!(result.is_err());
    }

    #[test]
    fn test_params_preserved() {
        let mut mgr = FileTransferManager::new();
        let mut params = HashMap::new();
        params.insert("content-type".into(), "image/png".into());
        params.insert("encoding".into(), "base64".into());

        let id = mgr.start_download("image.png".into(), Some(4096), params.clone());
        let transfer = mgr.get_transfer(id).unwrap();
        assert_eq!(transfer.params, params);

        mgr.complete_transfer(id).unwrap();
        let completed = &mgr.completed_transfers()[0];
        assert_eq!(completed.params, params);
    }
}
