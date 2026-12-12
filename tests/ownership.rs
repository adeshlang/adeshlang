use std::sync::Arc;

use adeshlang::types::value_optimized::BorrowHandle;
use adeshlang::utils::memory::OwnershipTracker;

#[test]
fn tracker_shared_borrow_and_release() {
    let t = Arc::new(OwnershipTracker::new_unique());
    // initially movable and valid
    assert!(t.is_valid());
    assert!(t.can_move());

    // a shared borrow should succeed and make can_move false
    assert!(t.try_borrow());
    assert!(t.is_borrowed());
    assert!(!t.can_move());

    // release borrow
    t.release_borrow();
    assert!(!t.is_borrowed());
    assert!(t.can_move());
}

#[test]
fn borrowhandle_clone_and_drop_updates_tracker() {
    let t = Arc::new(OwnershipTracker::new_unique());
    {
        let bh = BorrowHandle::new_shared(t.clone()).expect("new_shared");
        assert!(t.is_borrowed());
        let bh2 = bh.clone();
        // still borrowed
        assert!(t.is_borrowed());
        drop(bh);
        // still borrowed because bh2 exists
        assert!(t.is_borrowed());
        drop(bh2);
    }
    // all borrows dropped
    assert!(!t.is_borrowed());
}

#[test]
fn mark_moved_prevents_new_borrows_and_is_invalid() {
    let t = Arc::new(OwnershipTracker::new_unique());
    assert!(t.try_borrow());
    t.release_borrow();
    // mark moved
    t.mark_moved();
    assert!(!t.is_valid());
    // cannot borrow after moved
    assert!(!t.try_borrow());
}

#[test]
fn borrow_release_preserves_shared_owner_kind() {
    let tracker = OwnershipTracker::new_unique();
    tracker.mark_shared();

    assert!(tracker.try_borrow());
    tracker.release_borrow();

    assert_eq!(
        tracker.kind(),
        adeshlang::utils::memory::OwnershipKind::Shared
    );
    assert!(tracker.is_valid());
}

#[test]
fn borrow_release_does_not_resurrect_moved_owner() {
    let tracker = OwnershipTracker::new_unique();
    assert!(tracker.try_borrow());

    tracker.mark_moved();
    tracker.release_borrow();

    assert_eq!(
        tracker.kind(),
        adeshlang::utils::memory::OwnershipKind::Moved
    );
    assert!(!tracker.is_valid());
    assert!(!tracker.try_borrow());
}

#[cfg(debug_assertions)]
#[test]
fn mutable_borrow_release_does_not_resurrect_poisoned_owner() {
    let tracker = OwnershipTracker::new_unique();
    assert!(tracker.try_borrow_mut());

    tracker.poison();
    tracker.release_borrow_mut();

    assert_eq!(
        tracker.kind(),
        adeshlang::utils::memory::OwnershipKind::Poisoned
    );
    assert!(!tracker.is_valid());
}
