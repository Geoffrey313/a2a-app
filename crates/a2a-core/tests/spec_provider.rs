//! Integration tests for the local specification provider: resolution, title
//! derivation and every typed rejection, exercised through the public trait.

use std::fs;
use std::path::PathBuf;

use a2a_core::spec::{LocalSpecProvider, SpecError, SpecProvider, MAX_SPEC_BYTES};

fn scratch() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("a2a-spec-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn resolves_file_and_reads_title_from_heading() {
    let dir = scratch();
    let path = dir.join("spec.md");
    fs::write(&path, b"# Local Spec\n\nBody line.\n").unwrap();

    let provider = LocalSpecProvider::new();
    let doc = provider.resolve(path.to_str().unwrap()).unwrap();

    assert_eq!(doc.title, "Local Spec");
    assert_eq!(doc.source, path.to_string_lossy());
    assert!(doc.body.contains("Body line."));
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn locate_returns_the_final_file_path_without_reading() {
    let dir = scratch();
    // A directory whose sole Markdown is the file locate must resolve to.
    let specdir = dir.join("feature");
    fs::create_dir_all(&specdir).unwrap();
    let file = specdir.join("spec.md");
    fs::write(&file, b"# Feature\n\nBody.\n").unwrap();

    let located = LocalSpecProvider::new()
        .locate(specdir.to_str().unwrap())
        .unwrap();
    assert_eq!(located, file.to_string_lossy());

    // A plain file locates to itself.
    let direct = LocalSpecProvider::new()
        .locate(file.to_str().unwrap())
        .unwrap();
    assert_eq!(direct, file.to_string_lossy());
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn title_falls_back_to_file_stem_without_heading() {
    let dir = scratch();
    let path = dir.join("my-feature.md");
    fs::write(&path, b"no heading here\n").unwrap();

    let doc = LocalSpecProvider::new()
        .resolve(path.to_str().unwrap())
        .unwrap();

    assert_eq!(doc.title, "my-feature");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn relative_locator_joins_root() {
    let dir = scratch();
    fs::write(dir.join("spec.md"), b"# Rooted\n").unwrap();

    let doc = LocalSpecProvider::with_root(&dir)
        .resolve("spec.md")
        .unwrap();

    assert_eq!(doc.title, "Rooted");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn missing_source_is_not_found() {
    let dir = scratch();
    let err = LocalSpecProvider::new()
        .resolve(dir.join("absent.md").to_str().unwrap())
        .unwrap_err();
    assert_eq!(err, SpecError::NotFound);
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn empty_locator_is_not_found() {
    assert_eq!(
        LocalSpecProvider::new().resolve("   ").unwrap_err(),
        SpecError::NotFound
    );
}

#[test]
fn non_markdown_extension_is_rejected() {
    let dir = scratch();
    let path = dir.join("spec.txt");
    fs::write(&path, b"# Looks like markdown\n").unwrap();

    let err = LocalSpecProvider::new()
        .resolve(path.to_str().unwrap())
        .unwrap_err();

    assert_eq!(err, SpecError::NotMarkdown);
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn whitespace_only_body_is_empty() {
    let dir = scratch();
    let path = dir.join("blank.md");
    fs::write(&path, b"   \n\t\n").unwrap();

    let err = LocalSpecProvider::new()
        .resolve(path.to_str().unwrap())
        .unwrap_err();

    assert_eq!(err, SpecError::Empty);
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn invalid_utf8_is_unreadable() {
    let dir = scratch();
    let path = dir.join("binary.md");
    fs::write(&path, [0xff, 0xfe, 0x00, 0x9f]).unwrap();

    let err = LocalSpecProvider::new()
        .resolve(path.to_str().unwrap())
        .unwrap_err();

    assert!(matches!(err, SpecError::Unreadable { .. }));
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn oversized_file_is_rejected() {
    let dir = scratch();
    let path = dir.join("big.md");
    let body = vec![b'a'; (MAX_SPEC_BYTES as usize) + 16];
    fs::write(&path, &body).unwrap();

    let err = LocalSpecProvider::new()
        .resolve(path.to_str().unwrap())
        .unwrap_err();

    assert_eq!(
        err,
        SpecError::TooLarge {
            limit: MAX_SPEC_BYTES
        }
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn directory_resolves_to_readme() {
    let dir = scratch();
    fs::write(dir.join("README.md"), b"# Readme Spec\n").unwrap();
    fs::write(dir.join("other.md"), b"# Other\n").unwrap();

    let doc = LocalSpecProvider::new()
        .resolve(dir.to_str().unwrap())
        .unwrap();

    assert_eq!(doc.title, "Readme Spec");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn directory_resolves_to_sole_markdown() {
    let dir = scratch();
    fs::write(dir.join("only.md"), b"# Only\n").unwrap();
    fs::write(dir.join("notes.txt"), b"ignored\n").unwrap();

    let doc = LocalSpecProvider::new()
        .resolve(dir.to_str().unwrap())
        .unwrap();

    assert_eq!(doc.title, "Only");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn ambiguous_directory_is_rejected() {
    let dir = scratch();
    fs::write(dir.join("a.md"), b"# A\n").unwrap();
    fs::write(dir.join("b.md"), b"# B\n").unwrap();

    let err = LocalSpecProvider::new()
        .resolve(dir.to_str().unwrap())
        .unwrap_err();

    assert_eq!(err, SpecError::Ambiguous);
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn directory_without_markdown_is_not_found() {
    let dir = scratch();
    fs::write(dir.join("notes.txt"), b"nothing here\n").unwrap();

    let err = LocalSpecProvider::new()
        .resolve(dir.to_str().unwrap())
        .unwrap_err();

    assert_eq!(err, SpecError::NotFound);
    fs::remove_dir_all(&dir).ok();
}

// A named pipe with a Markdown name must be rejected as a non-regular file, and
// resolution must not block on it. A blocking open would hang this test, which
// has no writer for the pipe.
#[cfg(unix)]
#[test]
fn rejects_a_named_pipe_without_blocking() {
    use std::ffi::CString;

    let dir = scratch();
    let path = dir.join("spec.md");
    let c_path = CString::new(path.to_str().unwrap()).unwrap();
    let rc = unsafe { libc::mkfifo(c_path.as_ptr(), 0o644) };
    assert_eq!(rc, 0, "mkfifo failed to create the test pipe");

    let err = LocalSpecProvider::new()
        .resolve(path.to_str().unwrap())
        .unwrap_err();

    assert_eq!(err, SpecError::NotRegularFile);
    fs::remove_dir_all(&dir).ok();
}
