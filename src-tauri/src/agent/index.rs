//! Stable, human-friendly session numbers.
//!
//! IM users pick a session by typing `/switch 3`, so the number must mean the
//! same window for as long as that session lives. Numbers are therefore handed
//! out once, on first sight, and never recycled: when a session ends its slot
//! stays empty (`#1 #3 #4`) rather than shifting the sessions behind it, which
//! would silently retarget a `/list` the user is still looking at.
//!
//! Claude Code and Pi sessions share one number space so `/switch 3` is
//! unambiguous across agents.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;

/// Next number to hand out. Starts at 1: `#0` means nothing to a user.
static NEXT: AtomicU32 = AtomicU32::new(1);

static ASSIGNED: Mutex<Option<HashMap<String, u32>>> = Mutex::new(None);

/// The stable number for `session_id`, allocating one on first sight.
pub fn index_for(session_id: &str) -> u32 {
    let mut guard = ASSIGNED.lock().unwrap_or_else(|e| e.into_inner());
    let map = guard.get_or_insert_with(HashMap::new);
    if let Some(existing) = map.get(session_id) {
        return *existing;
    }
    let assigned = NEXT.fetch_add(1, Ordering::Relaxed);
    map.insert(session_id.to_string(), assigned);
    assigned
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assigns_increasing_indices_in_first_seen_order() {
        // Arrange / Act
        let a = index_for("sess-a");
        let b = index_for("sess-b");

        // Assert — 全局计数器被其他测试共享，只断言相对关系
        assert!(b > a, "second session must get a higher index: a={} b={}", a, b);
    }

    #[test]
    fn same_session_always_gets_the_same_index() {
        // 序号"终身不变"是 /switch <N> 能被信任的前提
        let first = index_for("sess-stable");
        let second = index_for("sess-stable");
        assert_eq!(first, second);
    }

    #[test]
    fn indices_start_at_one() {
        // 1-based：#0 对用户没有意义
        assert!(index_for("sess-any") >= 1);
    }

    #[test]
    fn concurrent_access_preserves_invariants() {
        // Regression test: multiple threads racing on the SAME session id must all
        // receive one identical number. A narrowed lock scope (e.g., lock-free read
        // before insert) would allow two threads to assign different numbers to one
        // session — this test catches that breakage by racing all threads on shared ids.
        const NUM_THREADS: usize = 4;
        const NUM_SHARED_SESSIONS: usize = 3;

        std::thread::scope(|s| {
            let mut handles = vec![];

            // All threads race on the same shared session ids
            for _t in 0..NUM_THREADS {
                let handle = s.spawn(move || {
                    let mut results = vec![];
                    for s in 0..NUM_SHARED_SESSIONS {
                        let sid = format!("concurrent-shared-s{}", s);
                        let idx = index_for(&sid);
                        results.push((sid, idx));
                    }
                    results
                });
                handles.push(handle);
            }

            let all_results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();

            // All threads calling index_for on same session id must get same number
            for s in 0..NUM_SHARED_SESSIONS {
                let sid = format!("concurrent-shared-s{}", s);
                let mut indices = vec![];
                for thread_results in &all_results {
                    for (sess_id, idx) in thread_results {
                        if sess_id == &sid {
                            indices.push(*idx);
                        }
                    }
                }
                assert_eq!(
                    indices.len(),
                    NUM_THREADS,
                    "all threads should have called index_for on session {}",
                    sid
                );
                // All collected indices for this session must be identical
                let first = indices[0];
                for idx in &indices[1..] {
                    assert_eq!(
                        *idx, first,
                        "all threads must get same index for {}: got {} and {}",
                        sid, first, idx
                    );
                }
            }

            // Distinct sessions never get the same number: collect one index per session
            let mut session_indices = std::collections::HashMap::new();
            for thread_results in all_results {
                for (sid, idx) in thread_results {
                    session_indices.insert(sid, idx);
                }
            }
            let mut seen_indices = std::collections::HashSet::new();
            for (_sid, idx) in session_indices {
                assert!(
                    seen_indices.insert(idx),
                    "index {} assigned to multiple distinct sessions, collision detected",
                    idx
                );
            }
        });
    }
}
