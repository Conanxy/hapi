use serde::Serialize;
use std::collections::HashMap;

#[cfg(any(target_os = "macos", test))]
use std::collections::HashSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryReading {
    bytes: u64,
    process_count: usize,
    incomplete: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct SessionMemory {
    pub reading: Option<MemoryReading>,
    pub shared: bool,
}

#[derive(Default, Serialize)]
pub struct RunnerMemory {
    pub process: Option<MemoryReading>,
    pub total: Option<MemoryReading>,
}

#[derive(Default)]
pub struct MemorySample {
    pub runner: RunnerMemory,
    pub sessions: HashMap<u32, SessionMemory>,
}

#[cfg(any(target_os = "macos", test))]
#[derive(Default)]
struct ProcessTree {
    pids: HashSet<u32>,
    incomplete: bool,
}

#[cfg(any(target_os = "macos", test))]
fn collect_tree(
    root: u32,
    children: &mut HashMap<u32, Option<Vec<u32>>>,
    read_children: &mut impl FnMut(u32) -> Option<Vec<u32>>,
) -> ProcessTree {
    let mut tree = ProcessTree::default();
    let mut pending = vec![root];
    while let Some(pid) = pending.pop() {
        if tree.pids.insert(pid) {
            match children.entry(pid).or_insert_with(|| read_children(pid)) {
                Some(next) => pending.extend(next.iter().copied()),
                None => tree.incomplete = true,
            }
        }
    }
    tree
}

#[cfg(any(target_os = "macos", test))]
fn summarize(tree: &ProcessTree, footprints: &HashMap<u32, u64>) -> Option<MemoryReading> {
    let mut bytes = 0;
    let mut process_count = 0;
    for pid in &tree.pids {
        if let Some(footprint) = footprints.get(pid) {
            bytes += footprint;
            process_count += 1;
        }
    }
    (process_count > 0).then_some(MemoryReading {
        bytes,
        process_count,
        incomplete: tree.incomplete || process_count < tree.pids.len(),
    })
}

#[cfg(any(target_os = "macos", test))]
fn collect(
    runner_pid: u32,
    session_pids: &[u32],
    mut read_children: impl FnMut(u32) -> Option<Vec<u32>>,
    mut read_memory: impl FnMut(u32) -> Option<u64>,
) -> MemorySample {
    let mut root_counts = HashMap::<u32, usize>::new();
    for &pid in session_pids {
        *root_counts.entry(pid).or_default() += 1;
    }

    let mut children = HashMap::new();
    let mut total = collect_tree(runner_pid, &mut children, &mut read_children);
    let mut session_counts = HashMap::<u32, usize>::new();
    let mut session_trees = HashMap::new();
    for (pid, count) in root_counts {
        let tree = collect_tree(pid, &mut children, &mut read_children);
        total.pids.extend(&tree.pids);
        total.incomplete |= tree.incomplete;
        for &pid in &tree.pids {
            *session_counts.entry(pid).or_default() += count;
        }
        session_trees.insert(pid, tree);
    }

    let footprints: HashMap<_, _> = total
        .pids
        .iter()
        .filter_map(|&pid| read_memory(pid).map(|bytes| (pid, bytes)))
        .collect();
    let process = footprints.get(&runner_pid).map(|&bytes| MemoryReading {
        bytes,
        process_count: 1,
        incomplete: false,
    });
    let sessions = session_trees
        .into_iter()
        .map(|(pid, tree)| {
            let shared = tree.pids.iter().any(|pid| session_counts[pid] > 1);
            (
                pid,
                SessionMemory {
                    reading: summarize(&tree, &footprints),
                    shared,
                },
            )
        })
        .collect();

    MemorySample {
        runner: RunnerMemory {
            process,
            total: summarize(&total, &footprints),
        },
        sessions,
    }
}

#[cfg(target_os = "macos")]
pub fn sample(runner_pid: u32, session_pids: &[u32]) -> MemorySample {
    collect(runner_pid, session_pids, child_pids, physical_footprint)
}

#[cfg(not(target_os = "macos"))]
pub fn sample(_: u32, _: &[u32]) -> MemorySample {
    MemorySample::default()
}

#[cfg(target_os = "macos")]
fn child_pids(pid: u32) -> Option<Vec<u32>> {
    let pid = libc::pid_t::try_from(pid).ok().filter(|&pid| pid > 0)?;
    let mut buffer: Vec<libc::pid_t> = vec![0; 32];
    loop {
        let buffer_bytes = libc::c_int::try_from(std::mem::size_of_val(buffer.as_slice())).ok()?;
        // libproc writes at most buffer_bytes to this initialized pid array.
        let (count, errno) = unsafe {
            *libc::__error() = 0;
            let count = libc::proc_listchildpids(pid, buffer.as_mut_ptr().cast(), buffer_bytes);
            (count, *libc::__error())
        };
        if count < 0 || (count == 0 && errno != 0) {
            return None;
        }
        let count = usize::try_from(count).ok()?;
        if count < buffer.len() {
            return Some(
                buffer[..count]
                    .iter()
                    .filter_map(|&pid| u32::try_from(pid).ok())
                    .filter(|&pid| pid > 0)
                    .collect(),
            );
        }
        let capacity = buffer.len().checked_mul(2)?;
        buffer.try_reserve_exact(capacity - buffer.len()).ok()?;
        buffer.resize(capacity, 0);
    }
}

#[cfg(target_os = "macos")]
fn physical_footprint(pid: u32) -> Option<u64> {
    let pid = libc::pid_t::try_from(pid).ok().filter(|&pid| pid > 0)?;
    let mut usage = std::mem::MaybeUninit::<libc::rusage_info_v2>::uninit();
    // With RUSAGE_INFO_V2, successful calls initialize one rusage_info_v2.
    let status =
        unsafe { libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V2, usage.as_mut_ptr().cast()) };
    if status != 0 {
        return None;
    }
    Some(unsafe { usage.assume_init() }.ri_phys_footprint)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sums_each_process_once_even_with_shared_and_nested_session_roots() {
        let mut reads = HashMap::new();
        let sample = collect(
            1,
            &[2, 2, 3, 6],
            |pid| {
                Some(match pid {
                    1 => vec![2, 5],
                    2 => vec![3],
                    3 => vec![4],
                    _ => Vec::new(),
                })
            },
            |pid| {
                *reads.entry(pid).or_insert(0) += 1;
                Some(u64::from(pid) * 10)
            },
        );
        assert_eq!(reads.len(), 6);
        assert!(reads.values().all(|&count| count == 1));
        assert_eq!(sample.runner.process.unwrap().bytes, 10);
        assert_eq!(sample.runner.total.unwrap().bytes, 210);
        assert_eq!(sample.sessions[&2].reading.unwrap().bytes, 90);
        assert_eq!(sample.sessions[&3].reading.unwrap().bytes, 70);
        assert!(sample.sessions[&2].shared && sample.sessions[&3].shared);
        assert!(!sample.sessions[&6].shared);
    }

    #[test]
    fn marks_partial_totals_and_does_not_report_missing_process_memory_as_zero() {
        let sample = collect(
            1,
            &[2, 4],
            |pid| match pid {
                1 => Some(vec![2]),
                2 => Some(vec![3]),
                3 => None,
                _ => Some(Vec::new()),
            },
            |pid| match pid {
                1 => Some(8),
                2 => Some(16),
                _ => None,
            },
        );
        assert_eq!(
            sample.runner.total,
            Some(MemoryReading {
                bytes: 24,
                process_count: 2,
                incomplete: true,
            })
        );
        assert!(sample.sessions[&2].reading.unwrap().incomplete);
        assert_eq!(sample.sessions[&4].reading, None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn measures_the_current_process_with_libproc() {
        let result = sample(std::process::id(), &[]);
        let runner = result.runner.process.expect("current process footprint");
        assert!(runner.bytes > 0);
        assert!(result.runner.total.unwrap().bytes >= runner.bytes);
    }
}
