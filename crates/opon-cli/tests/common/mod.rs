//! Runs the `opon` command on files made for the test.

// Not every test uses all of it.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};

/// A directory of its own that goes away in the end.
pub struct Directory(PathBuf);

impl Directory {
    /// Makes one with these files: paths and contents.
    pub fn new(files: &[(&str, &str)]) -> Directory {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let number = COUNT.fetch_add(1, Ordering::Relaxed);
        let name = format!("test-{}-{number}", std::process::id());
        let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
        std::fs::create_dir_all(&root).unwrap();
        let directory = Directory(root.canonicalize().unwrap());
        files
            .iter()
            .for_each(|(name, text)| directory.write(name, text));
        directory
    }
    pub fn write(&self, name: &str, text: &str) {
        let path = self.0.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    pub fn path(&self, name: &str) -> String {
        self.0.join(name).to_str().unwrap().to_string()
    }

    pub fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_opon"));
        command
            // Everything here is about the environment of quickjs-ng.
            .arg("--qjs")
            .args(args)
            .current_dir(&self.0)
            .stdin(Stdio::null())
            .env("OPON_REPL_HISTORY", "");
        command
    }
    #[track_caller]
    pub fn run(&self, args: &[&str]) -> Ran {
        Ran::new(self.command(args).output().unwrap(), &self.0)
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub struct Ran {
    pub code: Option<i32>,
    pub out: String,
    /// Without the directory's name.
    pub err: String,
}
impl Ran {
    pub fn new(output: Output, root: &Path) -> Ran {
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        let root = format!("{}/", root.display());
        Ran {
            code: output.status.code(),
            out: text(&output.stdout).replace(&root, ""),
            err: text(&output.stderr).replace(&root, ""),
        }
    }
    /// It ended well and printed this.
    #[track_caller]
    pub fn prints(&self, expected: &str) {
        assert_eq!(
            (self.code, &*self.err),
            (Some(0), ""),
            "stdout: {}",
            self.out
        );
        assert_eq!(self.out.trim_end(), expected.trim_end());
    }
    /// It failed, and the message has all of these.
    #[track_caller]
    pub fn fails(&self, parts: &[&str]) {
        assert_eq!(self.code, Some(1), "stderr: {}", self.err);
        for part in parts {
            assert!(self.err.contains(part), "no {part:?} in:\n{}", self.err);
        }
    }
}

/// Runs code as `opon -e` does.
#[track_caller]
pub fn eval(code: &str) -> Ran {
    Directory::new(&[]).run(&["-e", code])
}
