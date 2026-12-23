//! App build pipeline.

use std::path::{Component, Path, PathBuf};

/// Resolve `path` against `base`, lexically collapsing `.` and `..`.
pub(crate) fn resolve(base: &Path, path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in base.components().chain(path.components()) {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_relative_frontend_dist() {
        let base = Path::new("/app/src-tauri");
        assert_eq!(resolve(base, Path::new("../ui")), PathBuf::from("/app/ui"));
        assert_eq!(
            resolve(base, Path::new("ui/./dist")),
            PathBuf::from("/app/src-tauri/ui/dist")
        );
    }
}
