//! Programs in `data/`, whose output has to be what Node 24 printed for them:
//! `node data/x.mjs > data/x.txt 2>&1`.

mod common;
use common::Directory;

#[track_caller]
fn same_as_node(name: &str, source: &str, expected: &str) {
    let d = Directory::new(&[(name, source)]);
    // Both streams in one file, so that their order shows.
    let shell = "exec \"$0\" \"$1\" 2>&1";
    let output = std::process::Command::new("/bin/sh")
        .args(["-c", shell, env!("CARGO_BIN_EXE_opon"), name])
        .current_dir(d.path("."))
        .output()
        .unwrap();
    let shown = String::from_utf8_lossy(&output.stdout);
    for (number, (shown, expected)) in shown.lines().zip(expected.lines()).enumerate() {
        assert_eq!(shown, expected, "line {}", number + 1);
    }
    assert_eq!(shown.lines().count(), expected.lines().count());
    assert!(output.status.success());
}

#[test]
fn inspected_values() {
    same_as_node(
        "main.mjs",
        include_str!("data/inspect.mjs"),
        include_str!("data/inspect.txt"),
    );
}

#[test]
fn globals() {
    same_as_node(
        "main.mjs",
        include_str!("data/globals.mjs"),
        include_str!("data/globals.txt"),
    );
}

#[test]
fn erased_types() {
    same_as_node(
        "types.ts",
        include_str!("data/types.ts"),
        include_str!("data/types.txt"),
    );
}

/// Node has no decorators. The first part is what the translation of
/// TypeScript 5.9 prints, the rest follows the proposal.
#[test]
fn decorators() {
    same_as_node(
        "main.mjs",
        include_str!("../../opon-jit/tests/js/decorators.js"),
        include_str!("data/decorators.txt"),
    );
}
