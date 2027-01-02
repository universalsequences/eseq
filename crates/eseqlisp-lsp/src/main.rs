//! `eseqlisp-lsp`: a language server for eseqlisp over stdio.
//! `eseqlisp-lsp --check [FILE…]` prints diagnostics instead.

mod analysis;
mod natives;
mod server;
mod syntax;
mod workspace;
#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};
use workspace::{Severity, Workspace, is_dgenlisp};

/// Analysis recurses with the source's nesting, as the compiler does; this
/// is the budget the workspace gives that (`.cargo/config.toml`).
const STACK_SIZE: usize = 16 * 1024 * 1024;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let run = move || match args.split_first() {
        Some((flag, files)) if flag == "--check" => check(files),
        None => server::run(),
        Some((other, _)) => {
            eprintln!("unknown argument {other}\nusage: eseqlisp-lsp [--check [FILE…]]");
            2
        }
    };
    let worker = std::thread::Builder::new().stack_size(STACK_SIZE).spawn(run).expect("start the worker thread");
    std::process::exit(worker.join().unwrap_or(101));
}

/// The eseq checkout: `ESEQ_ROOT`, the nearest one above `start`, or the one
/// this binary was built from.
pub fn find_repo(start: Option<&Path>) -> Option<PathBuf> {
    let is_repo = |dir: &Path| dir.join("content/core/init.lisp").is_file();
    std::env::var_os("ESEQ_ROOT")
        .map(PathBuf::from)
        .into_iter()
        .chain(start.into_iter().flat_map(Path::ancestors).map(Path::to_path_buf))
        .chain(Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2).map(Path::to_path_buf))
        .find(|dir| is_repo(dir))
        .and_then(|dir| std::path::absolute(dir).ok())
}

/// The user's own Lisp, found as the app finds it (`resolve_user_lisp_root`).
pub fn user_root() -> Option<PathBuf> {
    let set = |name| std::env::var_os(name).filter(|value| !value.is_empty()).map(PathBuf::from);
    set("ESEQ_CONFIG_DIR").or_else(|| Some(set("HOME")?.join(".eseq.d"))).filter(|dir| dir.is_dir())
        .and_then(|dir| std::path::absolute(dir).ok())
}

fn check(files: &[String]) -> i32 {
    let here = std::env::current_dir().ok();
    let repo = find_repo(here.as_deref());
    let mut workspace = Workspace::new(repo.as_deref(), user_root().into_iter().collect());
    let mut paths: Vec<PathBuf> = Vec::new();
    for file in files {
        let path = match std::fs::canonicalize(file) {
            Ok(path) => path,
            Err(error) => {
                eprintln!("{file}: {error}");
                return 2;
            }
        };
        if is_dgenlisp(&path) {
            eprintln!("{file}: DGenLisp, skipped");
            continue;
        }
        if !workspace.files.contains_key(&path) {
            match std::fs::read_to_string(&path) {
                Ok(text) => workspace.set_text(&path, text),
                Err(error) => {
                    eprintln!("{file}: {error}");
                    return 2;
                }
            }
        }
        paths.push(path);
    }
    if files.is_empty() {
        paths = workspace.files.keys().cloned().collect();
        paths.sort();
    }
    let mut errors = 0;
    for path in &paths {
        let file = &workspace.files[path];
        for d in workspace.diagnostics(path) {
            let (line, column) = file.lines.position(&file.text, d.span.0);
            let level = if d.severity == Severity::Error { "error" } else { "warning" };
            errors += usize::from(d.severity == Severity::Error);
            println!("{}:{}:{}: {level}: {}", path.display(), line + 1, column + 1, d.message);
        }
    }
    i32::from(errors > 0)
}
