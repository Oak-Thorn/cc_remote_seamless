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
        // Regression test catching two distinct breakages:
        // (a) A narrowed lock scope that hands one session multiple numbers: caught by racing
        //     all threads on the same shared session ids and verifying each gets one identical
        //     number regardless of thread count.
        // (b) Two concurrently-first-seen distinct sessions colliding on the same number: caught
        //     by having each thread also call index_for on its own unique id and verifying all
        //     those unique ids receive distinct numbers from each other.
        const NUM_THREADS: usize = 4;
        const NUM_SHARED_SESSIONS: usize = 3;
        const NUM_UNIQUE_SESSIONS: usize = NUM_THREADS; // one per thread

        std::thread::scope(|s| {
            let mut handles = vec![];

            // All threads race on the same shared session ids, and each thread also
            // exercises a unique session id to catch cross-id collisions.
            for t in 0..NUM_THREADS {
                let handle = s.spawn(move || {
                    let mut results = vec![];
                    // Shared ids: all threads call index_for on each of these
                    for session_idx in 0..NUM_SHARED_SESSIONS {
                        let sid = format!("concurrent-shared-s{}", session_idx);
                        let idx = index_for(&sid);
                        results.push((sid, idx));
                    }
                    // Unique id: each thread also exercises its own id
                    let unique_sid = format!("concurrent-unique-t{}", t);
                    let idx = index_for(&unique_sid);
                    results.push((unique_sid, idx));
                    results
                });
                handles.push(handle);
            }

            let all_results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();

            // Assertion 1: Shared-id invariant.
            // All threads calling index_for on the same session id must get the same number.
            for session_idx in 0..NUM_SHARED_SESSIONS {
                let sid = format!("concurrent-shared-s{}", session_idx);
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

            // Assertion 2: Cross-id collision invariant.
            // Distinct sessions concurrently first-seen must never collide on the same number.
            // Collect indices for all unique-id sessions and assert they are all distinct.
            let mut unique_indices = vec![];
            for thread_results in &all_results {
                for (sess_id, idx) in thread_results {
                    if sess_id.starts_with("concurrent-unique-") {
                        unique_indices.push(*idx);
                    }
                }
            }
            assert_eq!(
                unique_indices.len(),
                NUM_UNIQUE_SESSIONS,
                "should have collected {} unique-session indices",
                NUM_UNIQUE_SESSIONS
            );
            let mut seen_unique_indices = std::collections::HashSet::new();
            for idx in unique_indices {
                assert!(
                    seen_unique_indices.insert(idx),
                    "index {} assigned to multiple distinct concurrent sessions, collision detected",
                    idx
                );
            }
        });
    }
}
