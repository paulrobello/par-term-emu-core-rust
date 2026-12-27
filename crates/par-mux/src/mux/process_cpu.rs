//! Cumulative process-group CPU for a pane's child process tree — the
//! data behind pane-info's `cpu_ms=` token.
//!
//! The pane's process group is walked as the OS parent-link tree:
//! portable-pty seats the child in its own process group/session on Unix,
//! so its live descendants carry its pgid, and the walk finds them without
//! a per-platform pgid API. Grandchildren a double-fork reparented to
//! init are missed. On Windows the same walk applies, and ConPTY's
//! conhost stays uncounted — it hosts the shell, it is not its child.
//! The whole OS process table is read per call, so the pane-info reply
//! takes it OFF the tree lock — the same discipline as the foreground
//! command's `ProcessTable` snapshot.

use std::collections::{HashMap, HashSet};

use sysinfo::{Pid, ProcessesToUpdate, System};

/// Cumulative CPU milliseconds across `root`'s process subtree (root
/// included), or `None` when `root` is absent from the process table (a
/// reaped or unknown pid). sysinfo's `accumulated_cpu_time` is already
/// CPU-milliseconds and may exceed wall time on a multi-core host.
pub(crate) fn group_cpu_ms(root: u32) -> Option<u64> {
    let mut system = match System::new() {
        Ok(system) => system,
        Err(_) => return None,
    };
    system.refresh_processes(ProcessesToUpdate::All, true);
    let table = system
        .processes()
        .iter()
        .map(|(pid, process)| {
            let entry = Entry {
                parent: process.parent(),
                start: process.start_time(),
                cpu_ms: process.accumulated_cpu_time(),
            };
            (*pid, entry)
        })
        .collect();
    subtree_cpu_ms(&table, Pid::from_u32(root))
}

/// The part of a process-table row that the walk reads.
struct Entry {
    parent: Option<Pid>,
    /// Start time in seconds, 0 when the OS would not say.
    start: u64,
    cpu_ms: u64,
}

fn subtree_cpu_ms(processes: &HashMap<Pid, Entry>, root_pid: Pid) -> Option<u64> {
    if !processes.contains_key(&root_pid) {
        return None;
    }
    // A parent link can name a pid that has since been reused (Windows never
    // rewrites it), which can close the links into a cycle: hence `seen`, and
    // the rule that a child is no older than its parent.
    let mut children: HashMap<Pid, Vec<Pid>> = HashMap::new();
    for (pid, process) in processes {
        let Some(parent) = process.parent else {
            continue;
        };
        let older_than_child = processes.get(&parent).is_some_and(|parent| {
            process.start == 0 || parent.start == 0 || process.start >= parent.start
        });
        if older_than_child {
            children.entry(parent).or_default().push(*pid);
        }
    }
    let mut total = 0u64;
    let mut stack = vec![root_pid];
    let mut seen = HashSet::new();
    while let Some(pid) = stack.pop() {
        if !seen.insert(pid) {
            continue;
        }
        if let Some(process) = processes.get(&pid) {
            total = total.saturating_add(process.cpu_ms);
            if let Some(kids) = children.get(&pid) {
                stack.extend_from_slice(kids);
            }
        }
    }
    Some(total)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::mpsc;
    use std::time::Duration;

    use sysinfo::Pid;

    use super::{group_cpu_ms, subtree_cpu_ms, Entry};

    fn table(rows: &[(u32, u32, u64, u64)]) -> HashMap<Pid, Entry> {
        rows.iter()
            .map(|&(pid, parent, start, cpu_ms)| {
                let parent = Some(Pid::from_u32(parent));
                let entry = Entry {
                    parent,
                    start,
                    cpu_ms,
                };
                (Pid::from_u32(pid), entry)
            })
            .collect()
    }

    fn walk(rows: &'static [(u32, u32, u64, u64)], root: u32) -> Option<u64> {
        let (done, result) = mpsc::channel();
        std::thread::spawn(move || done.send(subtree_cpu_ms(&table(rows), Pid::from_u32(root))));
        result
            .recv_timeout(Duration::from_secs(5))
            .expect("the walk ends")
    }

    /// Windows keeps a dead parent's pid in its children, so a new process
    /// that takes the pid becomes the apparent parent of its own ancestor.
    #[test]
    fn a_reused_ancestor_pid_neither_loops_nor_counts_the_ancestor() {
        // (pid, parent, start, cpu): 10 is the new root; 20 was started by
        // the dead previous owner of pid 10, and 30 descends from 20.
        const ROWS: &[(u32, u32, u64, u64)] = &[
            (10, 30, 9, 1),
            (20, 10, 5, 100),
            (30, 20, 6, 100),
            (40, 10, 9, 2),
        ];
        assert_eq!(walk(ROWS, 10), Some(3));
    }

    /// Start times have one-second resolution (and read 0 for a process
    /// that cannot be opened), so a cycle can survive the age rule.
    #[test]
    fn a_cycle_of_equal_start_times_ends_and_counts_each_process_once() {
        const ROWS: &[(u32, u32, u64, u64)] = &[(10, 20, 0, 1), (20, 10, 0, 2)];
        assert_eq!(walk(ROWS, 10), Some(3));
    }

    /// The test process is in the OS table, and by the time a test runs
    /// the binary's runtime init has burned measurable CPU. Bounded poll:
    /// a fresh nextest process can legitimately hold fewer than one
    /// scheduler tick (10 ms at 100 Hz) of CPU when the body runs, reading
    /// accumulated_cpu_time as 0 (measured on ubuntu CI); a few ms of the
    /// poll loop's own syscalls flip it positive.
    #[test]
    fn own_process_reports_cumulative_cpu() {
        let mut saw = None;
        for _ in 0..100 {
            if let Some(ms) = group_cpu_ms(std::process::id()) {
                if ms > 0 {
                    saw = Some(ms);
                    break;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(
            saw.is_some(),
            "a running test binary accumulates CPU within the poll window"
        );
    }

    /// A pid absent from the process table reads as unknown — no token,
    /// never a zero.
    #[test]
    fn an_absent_pid_reports_none() {
        assert_eq!(group_cpu_ms(u32::MAX - 1), None);
    }

    /// A real child burning CPU shows up in its own subtree sum — the
    /// accounting behind a pane's `cpu_ms` (cfg(unix): spawns `sh`).
    #[cfg(unix)]
    #[test]
    fn a_burning_child_accumulates_cpu() {
        let mut child = std::process::Command::new("sh")
            .arg("-c")
            .arg("i=0; while [ $i -lt 2000000 ]; do i=$((i+1)); done; sleep 5")
            .spawn()
            .expect("sh spawns");
        // Bounded poll: the child's accumulated CPU crosses zero well
        // inside its burn loop (2M arithmetic iterations).
        let mut saw = None;
        for _ in 0..100 {
            if let Some(ms) = group_cpu_ms(child.id()) {
                if ms > 0 {
                    saw = Some(ms);
                    break;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        child.kill().ok();
        child.wait().ok();
        let ms = saw.expect("a burning child accumulates CPU");
        assert!(ms > 0, "the burn landed: {ms}");
    }
}
