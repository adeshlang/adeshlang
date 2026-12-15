//! Memory Model Integration Test Suite (P0–P1)
//!
//! Modules: allocation, ownership, stress, failure, resources, plus legacy SSO/SAO checks.

mod allocation;
mod failure;
mod ownership;
mod resources;
mod stress;

#[cfg(test)]
mod legacy {
    use adeshlang::utils::memory::{
        Arena, BumpAllocator, OwnershipKind, OwnershipTracker, Shared, SsoString, Unique,
    };

    #[test]
    fn test_sso_threshold() {
        let short = SsoString::new("Hello");
        assert!(short.is_inline());
        assert_eq!(short.as_str(), "Hello");

        let exactly_22 = SsoString::new("1234567890123456789012");
        assert!(exactly_22.is_inline());

        let over_sso = SsoString::new("12345678901234567890123");
        assert!(!over_sso.is_inline());
    }

    #[test]
    fn test_ownership_tracker_cycle() {
        let tracker = OwnershipTracker::new_unique();
        assert_eq!(tracker.kind(), OwnershipKind::Unique);
        assert!(tracker.try_borrow());
        tracker.release_borrow();
        assert!(tracker.try_borrow_mut());
        tracker.release_borrow_mut();
    }

    #[test]
    fn test_shared_basic() {
        let shared1 = Shared::new(42);
        let shared2 = shared1.clone();
        assert_eq!(shared1.strong_count(), 2);
        drop(shared2);
        assert_eq!(shared1.strong_count(), 1);
    }

    #[test]
    fn test_unique_move() {
        let unique = Unique::new(100);
        assert_eq!(unique.into_inner(), 100);
    }

    #[test]
    fn test_weak_cycle() {
        let shared = Shared::new(999);
        let weak = shared.downgrade();
        assert!(weak.upgrade().is_some());
        drop(shared);
        assert!(weak.upgrade().is_none());
    }

    #[test]
    fn test_bump_allocator() {
        let mut bump = BumpAllocator::new();
        assert_eq!(*bump.alloc(12345i64), 12345);
        bump.reset();
        assert_eq!(bump.stats().0, 0);
    }

    #[test]
    fn test_arena() {
        let mut arena = Arena::new();
        assert_eq!(arena.generation(), 0);
        let _ = arena.alloc(10);
        arena.reset();
        assert_eq!(arena.generation(), 1);
    }
}
