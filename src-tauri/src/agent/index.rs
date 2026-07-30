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
    fn a_new_session_never_reuses_a_departed_slot() {
        // 会话退出后号位留空：复用会让用户手上刚看过的 /list 指向错误窗口
        let gone = index_for("sess-gone");
        let fresh = index_for("sess-fresh-after-gone");
        assert_ne!(fresh, gone);
        assert!(fresh > gone);
    }

    #[test]
    fn indices_start_at_one() {
        // 1-based：#0 对用户没有意义
        assert!(index_for("sess-any") >= 1);
    }
}
