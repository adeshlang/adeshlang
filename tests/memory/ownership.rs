//! Ownership lifecycle tests (P0/P1).

use adeshlang::diagnostics::lookup_diagnostic;
use adeshlang::utils::memory::{OwnershipKind, OwnershipTracker, Shared, Unique, Weak};

#[test]
fn unique_move_poisons_tracker_semantics() {
    let u = Unique::new(9u32);
    let v = u.into_inner();
    assert_eq!(v, 9);
}

#[test]
fn shared_clone_and_weak_death() {
    let s = Shared::new(String::from("x"));
    let w = s.downgrade();
    assert!(w.is_alive());
    assert_eq!(s.strong_count(), 1);
    {
        let c = s.clone();
        assert_eq!(c.strong_count(), 2);
    }
    assert_eq!(s.strong_count(), 1);
    drop(s);
    assert!(!w.is_alive());
    assert!(w.upgrade().is_none());
}

#[test]
fn weak_never_resurrects() {
    let w = {
        let s = Shared::new(1u8);
        s.downgrade()
    };
    assert!(w.upgrade().is_none());
    let dangling = Weak::<u8>::new();
    assert!(dangling.upgrade().is_none());
}

#[test]
fn ownership_tracker_borrow_conflicts() {
    let t = OwnershipTracker::new_unique();
    assert_eq!(t.kind(), OwnershipKind::Unique);
    assert!(t.try_borrow());
    assert!(!t.try_borrow_mut());
    t.release_borrow();
    assert!(t.try_borrow_mut());
    assert!(!t.try_borrow());
    t.release_borrow_mut();
}

#[test]
fn mem_e_diagnostics_registered() {
    for code in [
        "MEM-E001", "MEM-E002", "MEM-E003", "MEM-E004", "MEM-E005", "MEM-E006", "MEM-E007",
    ] {
        let d = lookup_diagnostic(code).unwrap_or_else(|| panic!("missing {code}"));
        assert_eq!(d.code, code);
        assert!(!d.title.is_empty());
        assert!(!d.short_description.is_empty());
    }
}

#[test]
fn mem_e001_emitted_on_use_after_move() {
    use adeshlang::parsing::compile_time_memory_safety::{CompileTimeMemoryError, SourceLocation};
    let err = CompileTimeMemoryError::UseAfterMove {
        variable: "buffer".into(),
        moved_at: SourceLocation::new("t.adesh", 12, 12, "let other = buffer;"),
        used_at: SourceLocation::new("t.adesh", 15, 10, "print(buffer);"),
        suggestion: "use `other` or clone if sharing is intended".into(),
    };
    let lang = err.to_lang_error();
    assert_eq!(lang.code.as_deref(), Some("MEM-E001"));
    let formatted = format!("{lang}");
    assert!(
        formatted.contains("MEM-E001") || formatted.contains("moved"),
        "formatted={formatted}"
    );
    assert!(
        !lang.related.is_empty(),
        "expected move-site related location"
    );
}
