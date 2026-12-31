use studio_core::{storage::Storage, workspace::Workspace};

fn setup() -> (tempfile::TempDir, Storage, Workspace) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("project");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("main.adesh"), b"\xef\xbb\xbfprint(42);\r\n").unwrap();
    let storage = Storage::open(temp.path().join("studio.sqlite3")).unwrap();
    let workspace = Workspace::open(&root, &storage).unwrap();
    (temp, storage, workspace)
}

#[test]
fn edits_save_exact_bom_and_crlf_and_reject_external_conflicts() {
    let (temp, storage, mut workspace) = setup();
    let page = workspace.list("", 0).unwrap();
    let doc = workspace.open_document(&page.entries[0].entry_id, &storage).unwrap();
    assert_eq!(doc.text, "print(42);\n");
    assert_eq!(doc.newline, "crlf");
    let updated = workspace.replace_text(&doc.document_id, doc.version, "print(43);\n".into(), &storage).unwrap();
    workspace.save(&doc.document_id, updated.version, &storage).unwrap();
    assert_eq!(std::fs::read(temp.path().join("project/main.adesh")).unwrap(), b"\xef\xbb\xbfprint(43);\r\n");
    std::fs::write(temp.path().join("project/main.adesh"), "external").unwrap();
    assert_eq!(workspace.save(&doc.document_id, updated.version, &storage).unwrap_err().code, "disk_conflict");
}

#[test]
fn rejects_traversal_stale_versions_binary_and_oversized_content() {
    let (temp, storage, mut workspace) = setup();
    assert_eq!(workspace.list("../", 0).unwrap_err().code, "path_outside_root");
    assert_eq!(workspace.list("C:\\Windows", 0).unwrap_err().code, "path_outside_root");
    std::fs::write(temp.path().join("project/object.adob"), b"ADOB\0").unwrap();
    let page = workspace.list("", 0).unwrap();
    let binary = page.entries.iter().find(|e| e.name == "object.adob").unwrap();
    assert_eq!(workspace.open_document(&binary.entry_id, &storage).unwrap_err().code, "unsupported_encoding");
    let source = page.entries.iter().find(|e| e.name == "main.adesh").unwrap();
    let doc = workspace.open_document(&source.entry_id, &storage).unwrap();
    assert_eq!(workspace.replace_text(&doc.document_id, doc.version + 1, "x".into(), &storage).unwrap_err().code, "version_conflict");
    assert_eq!(workspace.replace_text(&doc.document_id, doc.version, "x".repeat(2 * 1024 * 1024 + 1), &storage).unwrap_err().code, "file_too_large");
}

#[test]
fn recovery_survives_reopen_without_overwriting_disk() {
    let (temp, storage, mut workspace) = setup();
    let entry = workspace.list("", 0).unwrap().entries.remove(0);
    let doc = workspace.open_document(&entry.entry_id, &storage).unwrap();
    workspace.replace_text(&doc.document_id, doc.version, "unsaved 日本語 😀".into(), &storage).unwrap();
    drop(workspace);
    drop(storage);
    let storage = Storage::open(temp.path().join("studio.sqlite3")).unwrap();
    let mut workspace = Workspace::open(&temp.path().join("project"), &storage).unwrap();
    let entry = workspace.list("", 0).unwrap().entries.remove(0);
    let doc = workspace.open_document(&entry.entry_id, &storage).unwrap();
    assert_eq!(doc.text, "print(42);\n");
    assert_eq!(doc.recovery_text.as_deref(), Some("unsaved 日本語 😀"));
    assert_eq!(std::fs::read(temp.path().join("project/main.adesh")).unwrap(), b"\xef\xbb\xbfprint(42);\r\n");
}

#[test]
fn run_requires_saved_and_unchanged_document() {
    let (_temp, storage, mut workspace) = setup();
    let entry = workspace.list("", 0).unwrap().entries.remove(0);
    let doc = workspace.open_document(&entry.entry_id, &storage).unwrap();
    assert!(workspace.run_input(&doc.document_id, doc.version).is_ok());
    let next = workspace.replace_text(&doc.document_id, doc.version, "print(7);".into(), &storage).unwrap();
    assert_eq!(workspace.run_input(&doc.document_id, next.version).unwrap_err().code, "unsaved_changes");
}

#[test]
fn task_input_allows_adl_only_for_check_mode() {
    let (temp, storage, mut workspace) = setup();
    std::fs::write(temp.path().join("project/adesh.adl"), "[project]\nname = \"demo\"\n").unwrap();
    let entry = workspace.list("", 0).unwrap().entries.into_iter().find(|e| e.name == "adesh.adl").unwrap();
    let doc = workspace.open_document(&entry.entry_id, &storage).unwrap();
    assert!(workspace.task_input(&doc.document_id, doc.version, studio_core::contracts::RunMode::Check).is_ok());
    assert_eq!(workspace.task_input(&doc.document_id, doc.version, studio_core::contracts::RunMode::Interpreter).unwrap_err().code, "unsupported_capability");
    assert_eq!(workspace.task_input(&doc.document_id, doc.version, studio_core::contracts::RunMode::Test).unwrap_err().code, "unsupported_capability");
}

#[cfg(unix)]
#[test]
fn symlinks_cannot_escape_the_grant() {
    use std::os::unix::fs::symlink;
    let (temp, _, mut workspace) = setup();
    symlink(temp.path(), temp.path().join("project/escape")).unwrap();
    assert!(workspace.list("escape", 0).is_err());
}

#[test]
fn quick_open_and_text_search_stay_inside_the_workspace() {
    let (temp, storage, mut workspace) = setup();
    let root = temp.path().join("project");
    std::fs::create_dir_all(root.join("src/deep")).unwrap();
    std::fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
    std::fs::write(root.join("src/deep/helper.adesh"), "let greeting = \"日本 Needle\";\nprint(greeting);\n").unwrap();
    std::fs::write(root.join("node_modules/pkg/helper.adesh"), "needle").unwrap();
    std::fs::write(root.join("blob.bin"), b"needle\0").unwrap();
    std::fs::write(temp.path().join("outside.adesh"), "needle").unwrap();

    let files = workspace.find_files("helpr").unwrap();
    assert_eq!(files.iter().map(|f| f.relative_path.as_str()).collect::<Vec<_>>(), ["src/deep/helper.adesh"]);
    let doc = workspace.open_document(&files[0].entry_id, &storage).unwrap();
    assert!(doc.text.contains("Needle"));

    let (matches, truncated) = workspace.search_text("needle", false).unwrap();
    assert!(!truncated);
    assert_eq!(matches.len(), 1);
    assert_eq!((matches[0].line, matches[0].character, matches[0].length), (0, 19, 6));
    assert!(workspace.search_text("needle", true).unwrap().0.is_empty());
    assert_eq!(workspace.search_text("", false).unwrap_err().code, "invalid_request");
}

#[test]
fn creates_and_renames_without_overwriting_and_keeps_open_paths_current() {
    let (temp, storage, mut workspace) = setup();
    let folder = workspace.create_entry("", "src", true).unwrap();
    assert!(folder.is_directory);
    let file = workspace.create_entry("src", "日本.rs", false).unwrap();
    let doc = workspace.open_document(&file.entry_id, &storage).unwrap();
    assert!(doc.text.is_empty());
    assert!(workspace.create_entry("src", "日本.rs", false).is_err());
    assert!(workspace.create_entry("", "../escape", false).is_err());
    assert!(workspace.create_entry("", "CON.txt", false).is_err());
    assert!(workspace.create_entry("", "trailing. ", false).is_err());
    workspace.rename_entry(&folder.entry_id, "source", &storage).unwrap();
    assert_eq!(workspace.documents()[0].relative_path, "source/日本.rs");
    let updated = workspace.replace_text(&doc.document_id, doc.version, "hello".into(), &storage).unwrap();
    assert_eq!(workspace.rename_entry(&file.entry_id, "other.rs", &storage).unwrap_err().code, "unsaved_changes");
    workspace.save(&doc.document_id, updated.version, &storage).unwrap();
    assert_eq!(std::fs::read_to_string(temp.path().join("project/source/日本.rs")).unwrap(), "hello");
    workspace.close_document(&doc.document_id, false, &storage).unwrap();
    let renamed = workspace.rename_entry(&file.entry_id, "other.rs", &storage).unwrap();
    let reopened = workspace.open_document(&renamed.entry_id, &storage).unwrap();
    assert_eq!(doc.document_id, reopened.document_id);
    assert_eq!(reopened.text, "hello");
}

#[test]
fn rename_blocks_unresolved_recovery_even_after_document_is_closed() {
    let (temp, storage, mut workspace) = setup();
    let entry = workspace.list("", 0).unwrap().entries.remove(0);
    let doc = workspace.open_document(&entry.entry_id, &storage).unwrap();
    workspace.replace_text(&doc.document_id, doc.version, "recover me".into(), &storage).unwrap();
    drop(workspace);
    let mut workspace = Workspace::open(&temp.path().join("project"), &storage).unwrap();
    let entry = workspace.list("", 0).unwrap().entries.remove(0);
    assert_eq!(workspace.rename_entry(&entry.entry_id, "renamed.adesh", &storage).unwrap_err().code, "unsaved_changes");
    assert!(temp.path().join("project/main.adesh").exists());
}

#[test]
fn remembers_trust_and_restricted_choices_for_each_folder() {
    let (temp, storage, mut workspace) = setup();
    assert!(!workspace.info().trust_decided);
    workspace.set_trust(false, &storage).unwrap();
    let mut reopened = Workspace::open(&temp.path().join("project"), &storage).unwrap();
    assert!(reopened.info().trust_decided);
    assert!(!reopened.info().trusted);
    assert!(reopened.require_trust().is_err());
    reopened.set_trust(true, &storage).unwrap();
    assert!(Workspace::open(&temp.path().join("project"), &storage).unwrap().info().trusted);
    reopened.set_trust(false, &storage).unwrap();
    assert!(!Workspace::open(&temp.path().join("project"), &storage).unwrap().info().trusted);
}

#[cfg(windows)]
#[test]
fn recycles_a_fixture_folder_and_removes_its_clean_open_documents() {
    let (temp, storage, mut workspace) = setup();
    let folder = workspace.create_entry("", "recycle-fixture", true).unwrap();
    let file = workspace.create_entry("recycle-fixture", "sample.txt", false).unwrap();
    let doc = workspace.open_document(&file.entry_id, &storage).unwrap();
    let updated = workspace.replace_text(&doc.document_id, doc.version, "protected".into(), &storage).unwrap();
    assert_eq!(workspace.delete_entry(&folder.entry_id, &storage).unwrap_err().code, "unsaved_changes");
    assert!(temp.path().join("project/recycle-fixture/sample.txt").exists());
    workspace.save(&doc.document_id, updated.version, &storage).unwrap();
    workspace.delete_entry(&folder.entry_id, &storage).unwrap();
    assert!(!temp.path().join("project/recycle-fixture").exists());
    assert!(temp.path().join("project/main.adesh").exists());
    assert!(workspace.documents().is_empty());
    assert!(workspace.open_document(&file.entry_id, &storage).is_err());
}
