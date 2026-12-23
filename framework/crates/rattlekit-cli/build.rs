//! Records the commit the CLI is built from, for the git pin `init` writes.

use std::path::Path;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    // Only our own checkout: a source tarball unpacked inside another
    // repository must not pin that repository's commit.
    if !root.join(".git").exists() {
        return;
    }
    let git = |args: &[&str]| {
        let output = Command::new("git").arg("-C").arg(&root).args(args).output();
        output
            .ok()
            .filter(|out| out.status.success())
            .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
    };
    for name in ["HEAD", "refs", "packed-refs"] {
        if let Some(path) = git(&["rev-parse", "--git-path", name]) {
            let path = root.join(path);
            if path.exists() {
                println!("cargo:rerun-if-changed={}", path.display());
            }
        }
    }
    let Some(head) = git(&["rev-parse", "HEAD"]) else {
        return;
    };
    let tag = format!("refs/tags/v{}^{{commit}}", env!("CARGO_PKG_VERSION"));
    if git(&["rev-parse", "--verify", "--quiet", &tag]).as_ref() != Some(&head) {
        println!("cargo:rustc-env=RATTLEKIT_REV={head}");
    }
}
