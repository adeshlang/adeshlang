//! Phase 28 execution tests for ownership helpers, concurrent shared/weak
//! reference counting, and CLI resource-trace opt-in parsing.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};
use std::thread;

use adesh_runtime::async_rt::channel::{bounded, oneshot};
use adesh_runtime::resource_trace::{
    get_resource_trace_report, reset_resource_trace, set_active_process_count,
    set_resource_tracing_enabled, trace_process_release, trace_process_spawn,
};
use adeshlang::cli::ParsedArgs;
use adeshlang::utils::memory::{OwnershipTracker, Shared, Unique};

#[test]
fn weak_reference_never_resurrects_destroyed_shared() {
    let weak = {
        let shared = Shared::new(42_u32);
        let weak = shared.downgrade();
        assert!(weak.upgrade().is_some());
        assert_eq!(*weak.upgrade().unwrap(), 42);
        weak
    };
    assert!(!weak.is_alive());
    assert!(weak.upgrade().is_none());
}

#[test]
fn unique_is_move_only_and_drop_poisons_tracker_in_debug() {
    let unique = Unique::new(String::from("owned"));
    assert!(unique.try_borrow());
    unique.release_borrow();

    let moved = unique.into_inner();
    assert_eq!(moved, "owned");

    #[cfg(debug_assertions)]
    {
        let unique = Unique::new(99_i32);
        assert!(unique.try_borrow());
        unique.release_borrow();
        // Force Drop so the tracker is poisoned in debug builds.
        let tracker = OwnershipTracker::new_unique();
        assert!(tracker.is_valid());
        tracker.mark_moved();
        assert!(!tracker.is_valid());
        assert!(!tracker.try_borrow());
        drop(unique);
    }
}

#[test]
fn moved_owner_cannot_be_borrowed_again() {
    let tracker = OwnershipTracker::new_unique();
    assert!(tracker.try_borrow());
    tracker.release_borrow();
    tracker.mark_moved();
    assert!(!tracker.is_valid());
    assert!(!tracker.can_move());
    assert!(!tracker.try_borrow());
    assert!(!tracker.try_borrow_mut());
}

#[test]
fn concurrent_shared_clones_and_weak_upgrades_are_race_free() {
    let shared = Shared::new(AtomicUsize::new(0));
    let barrier = Arc::new(Barrier::new(8));
    let mut handles = Vec::new();

    for _ in 0..4 {
        let shared = shared.clone();
        let barrier = barrier.clone();
        handles.push(thread::spawn(move || {
            barrier.wait();
            for _ in 0..1_000 {
                shared.get().fetch_add(1, Ordering::Relaxed);
                let weak = shared.downgrade();
                assert!(weak.upgrade().is_some());
            }
        }));
    }

    for _ in 0..4 {
        let weak = shared.downgrade();
        let barrier = barrier.clone();
        handles.push(thread::spawn(move || {
            barrier.wait();
            for _ in 0..1_000 {
                if let Some(strong) = weak.upgrade() {
                    strong.get().fetch_add(1, Ordering::Relaxed);
                }
            }
        }));
    }

    for handle in handles {
        handle.join().expect("worker");
    }

    assert!(shared.get().load(Ordering::Relaxed) >= 4_000);
    let final_weak = shared.downgrade();
    drop(shared);
    assert!(!final_weak.is_alive());
    assert!(final_weak.upgrade().is_none());
}

#[test]
fn nested_shared_ownership_drops_inner_when_last_outer_goes_away() {
    let inner = Shared::new(7_u8);
    let outer = Shared::new(inner.clone());
    let weak_inner = inner.downgrade();
    drop(inner);
    assert!(weak_inner.upgrade().is_some());
    drop(outer);
    assert!(weak_inner.upgrade().is_none());
}

#[test]
fn resource_trace_flag_parses_and_is_opt_in() {
    let args = ["adesh", "run", "example.adesh", "--trace-resources"].map(str::to_string);
    let parsed = ParsedArgs::parse(&args).expect("parse");
    assert!(parsed.config.trace_resources);

    let plain = ["adesh", "run", "example.adesh"].map(str::to_string);
    let parsed = ParsedArgs::parse(&plain).expect("parse plain");
    assert!(!parsed.config.trace_resources);
}

#[test]
fn resource_trace_records_release_events_when_enabled() {
    reset_resource_trace();
    set_resource_tracing_enabled(true);
    set_active_process_count(1);
    trace_process_spawn(11, 22);
    set_active_process_count(0);
    trace_process_release(11, true);

    let report = get_resource_trace_report();
    assert!(report.enabled);
    assert_eq!(report.process_spawns, 1);
    assert_eq!(report.process_releases, 1);
    assert!(
        report
            .events
            .iter()
            .any(|e| e.kind.as_str() == "process.release")
    );
    assert!(report.format().contains("process.release"));

    set_resource_tracing_enabled(false);
    reset_resource_trace();
}

#[test]
fn async_channel_drop_emits_open_and_close_trace() {
    reset_resource_trace();
    set_resource_tracing_enabled(true);

    let (tx, rx) = bounded::<i64>(2);
    let id = tx.channel_id();
    assert_eq!(id, rx.channel_id());
    let mid = {
        let report = get_resource_trace_report();
        assert_eq!(report.channel_opens, 1);
        assert_eq!(report.active_channels, 1);
        assert!(
            report
                .events
                .iter()
                .any(|e| e.kind.as_str() == "channel.open" && e.id == id)
        );
        report.channel_opens
    };
    drop(tx);
    // Last sender closes the channel while the receiver may still be alive.
    {
        let report = get_resource_trace_report();
        assert_eq!(report.channel_opens, mid);
        assert_eq!(report.channel_closes, 1);
        assert_eq!(report.active_channels, 0);
    }
    drop(rx);
    {
        let report = get_resource_trace_report();
        assert_eq!(report.channel_closes, 1);
    }

    let (otx, orx) = oneshot::<i64>();
    let oid = otx.channel_id();
    drop(otx);
    drop(orx);
    let report = get_resource_trace_report();
    assert!(report.channel_opens >= 2);
    assert!(report.channel_closes >= 2);
    assert!(
        report
            .events
            .iter()
            .any(|e| e.kind.as_str() == "channel.close" && e.id == oid)
    );
    assert!(report.format().contains("channel.close"));

    set_resource_tracing_enabled(false);
    reset_resource_trace();
}
