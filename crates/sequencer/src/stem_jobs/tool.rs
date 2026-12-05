//! Where the `eseq-stems` tool is (spores-spec §4.2).
//!
//! Like the DGenLisp compiler it is fetched, not tracked:
//! `scripts/fetch_stem_tools.sh` installs the environment pinned in
//! `content/stem-tools.lock` under `crates/sequencer/tools/stem-tools/` for
//! development and under Application Support for release builds.
//!
//! Overrides, checked in order:
//! - `ESEQ_STEM_TOOLS=/abs/path/to/eseq-stems`: the executable itself.
//! - `ESEQ_STEM_TOOLS_ROOT=/abs/dir`: an install root (a worktree pointing at
//!   the main checkout's install, like `ESEQ_DGEN_TOOLCHAIN_ROOT`).

use std::path::{Path, PathBuf};

use crate::app_paths::AppPaths;

pub const TOOL_NAME: &str = "eseq-stems";
pub const FETCH_SCRIPT: &str = "scripts/fetch_stem_tools.sh";

/// The install root for this layout.
pub fn default_root(paths: &AppPaths) -> PathBuf {
    match paths {
        AppPaths::Dev { sequencer_dir, .. } => sequencer_dir.join("tools").join("stem-tools"),
        AppPaths::Release { application_support, .. } => application_support.join("stem-tools"),
    }
}

/// The executable inside an install root: `bin/eseq-stems`, else
/// `eseq-stems` at the top.
pub fn executable_in(root: &Path) -> PathBuf {
    let bin = root.join("bin").join(TOOL_NAME);
    if bin.is_file() { bin } else { root.join(TOOL_NAME) }
}

/// The tool to run, or why there is none (naming the fetch script).
pub fn resolve_tool() -> Result<PathBuf, String> {
    resolve_with(
        std::env::var_os("ESEQ_STEM_TOOLS").map(PathBuf::from),
        std::env::var_os("ESEQ_STEM_TOOLS_ROOT").map(PathBuf::from),
        &default_root(crate::app_paths::app_paths()),
    )
}

fn resolve_with(tool: Option<PathBuf>, root: Option<PathBuf>, default_root: &Path) -> Result<PathBuf, String> {
    let (candidate, source) = match (tool, root) {
        (Some(tool), _) => (tool, "ESEQ_STEM_TOOLS"),
        (None, Some(root)) => (executable_in(&root), "ESEQ_STEM_TOOLS_ROOT"),
        (None, None) => (executable_in(default_root), "the default install"),
    };
    if candidate.is_file() {
        return Ok(candidate);
    }
    Err(format!(
        "The stem tools are not installed ({TOOL_NAME} not found at {}, from {source}). \
         Run ./{FETCH_SCRIPT} at the repo root to install the environment pinned in \
         content/stem-tools.lock.",
        candidate.display()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_stem_tool_names_the_fetch_script() {
        let dir = tempfile::tempdir().unwrap();
        let error = resolve_with(None, None, dir.path()).unwrap_err();
        assert!(error.contains("scripts/fetch_stem_tools.sh"), "{error}");

        std::fs::create_dir_all(dir.path().join("bin")).unwrap();
        std::fs::write(dir.path().join("bin").join(TOOL_NAME), b"#!/bin/sh\n").unwrap();
        assert_eq!(resolve_with(None, Some(dir.path().into()), Path::new("/none")).unwrap(), dir.path().join("bin").join(TOOL_NAME));
        assert_eq!(resolve_with(None, None, dir.path()).unwrap(), dir.path().join("bin").join(TOOL_NAME));
    }
}
