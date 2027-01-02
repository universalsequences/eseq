//! Every eseqlisp file together: which definition a name means, by the
//! compiler's order (locals, this module, `:refer`s, the flat table, natives).

use crate::analysis::{Def, DefKind, FileIndex, Local, Ref, SPECIAL_FORMS, Span};
use crate::natives::{self, Native};
use eseqlisp::compiler::REMOVED_HOST_NAMESPACES;
use eseqlisp::modules::{CORE_NAMESPACES, IMPLICIT_MODULE, split_qualified};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Names the host binds outside the native tables.
/// (the panel ones: `{kind}-ui-current-fx` in sequencer/src/ui/custom_ui.rs).
const HOST_GLOBALS: &[&str] = &[
    "THEME", "else", "midi-fx-ui-current-fx", "midi-fx-ui-current-name", "audio-fx-ui-current-fx", "audio-fx-ui-current-name",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Error = 1,
    Warning = 2,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Diagnostic {
    pub span: Span,
    pub severity: Severity,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Target {
    Local(usize),
    /// A definition: its file and index there.
    Def(PathBuf, usize),
    Native(String),
    Special(&'static str),
    /// `alias/name` with no such import.
    UnknownAlias(String),
    UnknownModule(String),
    /// The module is known and has no such definition.
    Missing { module: String, name: String },
    Unresolved,
}

pub struct Workspace {
    roots: Vec<PathBuf>,
    pub files: HashMap<PathBuf, FileIndex>,
    stamps: HashMap<PathBuf, SystemTime>,
    /// Open in the editor: the buffer wins over the disk.
    pub open: HashSet<PathBuf>,
    pub natives: BTreeMap<String, Native>,
    modules: BTreeMap<String, Vec<PathBuf>>,
    /// Names defined in files with no `(module …)`.
    flat: BTreeMap<String, Vec<(PathBuf, usize)>>,
}

/// DGenLisp is another language in the same extension.
pub fn is_dgenlisp(path: &Path) -> bool {
    path.file_name().is_some_and(|name| name == "dsp.lisp")
        || path.components().any(|part| part.as_os_str() == "defmacros")
}

fn is_panel(path: &Path) -> bool {
    path.file_name().is_some_and(|name| name == "ui.lisp")
}

impl Workspace {
    pub fn new(repo: Option<&Path>, extra_roots: Vec<PathBuf>) -> Self {
        let mut roots: Vec<PathBuf> = repo.map(|repo| repo.join("content")).into_iter().collect();
        roots.extend(extra_roots);
        let mut workspace = Self {
            roots,
            files: HashMap::new(),
            stamps: HashMap::new(),
            open: HashSet::new(),
            natives: natives::load(repo),
            modules: BTreeMap::new(),
            flat: BTreeMap::new(),
        };
        workspace.refresh();
        workspace
    }

    /// Rereads files that changed on disk since the last look.
    pub fn refresh(&mut self) {
        let mut found = Vec::new();
        let mut visited = HashSet::new();
        for root in &self.roots {
            lisp_files(root, &mut visited, &mut found);
        }
        let present: HashSet<&PathBuf> = found.iter().map(|(path, _)| path).collect();
        let open = &self.open;
        self.files.retain(|path, _| present.contains(path) || open.contains(path));
        for (path, modified) in &found {
            if self.open.contains(path) || (self.files.contains_key(path) && self.stamps.get(path) == Some(modified)) {
                continue;
            }
            if let Ok(text) = std::fs::read_to_string(path) {
                self.files.insert(path.clone(), FileIndex::new(text));
                self.stamps.insert(path.clone(), *modified);
            }
        }
        self.rebuild();
    }

    pub fn set_text(&mut self, path: &Path, text: String) {
        self.open.insert(path.to_path_buf());
        self.files.insert(path.to_path_buf(), FileIndex::new(text));
        self.rebuild();
    }

    pub fn close(&mut self, path: &Path) {
        self.open.remove(path);
        self.stamps.remove(path);
        self.refresh();
    }

    fn rebuild(&mut self) {
        self.modules.clear();
        self.flat.clear();
        for (path, file) in &self.files {
            match &file.module {
                Some((module, _)) => self.modules.entry(module.clone()).or_default().push(path.clone()),
                None => {
                    for (index, def) in file.defs.iter().enumerate() {
                        self.flat.entry(def.name.clone()).or_default().push((path.clone(), index));
                    }
                }
            }
            // Widgets and hooks register under their bare name everywhere.
            if file.module.is_some() {
                for (index, def) in file.defs.iter().enumerate() {
                    if matches!(def.kind, DefKind::Widget | DefKind::Hook | DefKind::Process) {
                        self.flat.entry(def.name.clone()).or_default().push((path.clone(), index));
                    }
                }
            }
        }
        // Shared files before the one-off instrument panels, then by path.
        self.modules.values_mut().for_each(|paths| paths.sort());
        self.flat.values_mut().for_each(|defs| defs.sort_by(|(a, i), (b, j)| (is_panel(a), a, i).cmp(&(is_panel(b), b, j))));
    }

    pub fn module_names(&self) -> impl Iterator<Item = &String> {
        self.modules.keys()
    }

    pub fn module_file(&self, module: &str) -> Option<&PathBuf> {
        self.modules.get(module)?.first()
    }

    /// Definitions in a module, across every file that declares it.
    fn module_defs<'a>(&'a self, module: &str) -> impl Iterator<Item = (&'a PathBuf, usize, &'a Def)> {
        self.modules.get(module).into_iter().flatten().flat_map(|path| {
            self.files[path].defs.iter().enumerate().map(move |(index, def)| (path, index, def))
        })
    }

    pub fn exports(&self, module: &str) -> Vec<(&PathBuf, usize, &Def)> {
        self.module_defs(module).filter(|(path, _, def)| self.is_exported(path, &def.name)).collect()
    }

    /// Names every file sees: those of files with no module, one-off
    /// instrument panels aside, and registered widgets and hooks.
    pub fn shared_defs(&self) -> impl Iterator<Item = &Def> {
        self.flat
            .values()
            .flatten()
            .filter(|(path, _)| !is_panel(path))
            .map(|(path, index)| &self.files[path].defs[*index])
            .filter(|def| def.kind != DefKind::Possible)
    }

    fn is_exported(&self, path: &Path, name: &str) -> bool {
        let file = &self.files[path];
        file.module.as_ref().is_none_or(|(module, _)| CORE_NAMESPACES.contains(&module.as_str()))
            || file.exports.iter().any(|(export, _)| export == name)
    }

    /// Whether this definition is real: a guessed one needs a macro behind it.
    fn is_real(&self, path: &Path, def: &Def) -> bool {
        match &def.via {
            None => true,
            // Only among written definitions: guesses can name each other.
            Some(head) => {
                let via = self.lookup_among(path, head, |_, def| def.via.is_none());
                self.def(&via).is_some_and(|via| via.kind == DefKind::Macro)
            }
        }
    }

    fn find_in_module(&self, module: &str, name: &str) -> Option<Target> {
        self.find_among(module, name, |path, def| self.is_real(path, def))
    }

    fn find_among(&self, module: &str, name: &str, accept: impl Fn(&Path, &Def) -> bool) -> Option<Target> {
        self.module_defs(module)
            .find(|(path, _, def)| def.name == name && accept(path, def))
            .map(|(path, index, _)| Target::Def(path.clone(), index))
    }

    /// What `name`, written in `path` and not a local there, refers to.
    pub fn lookup(&self, path: &Path, name: &str) -> Target {
        self.lookup_among(path, name, |path, def| self.is_real(path, def))
    }

    /// [`Self::lookup`], seeing only the definitions `accept` allows.
    fn lookup_among(&self, path: &Path, name: &str, accept: impl Fn(&Path, &Def) -> bool + Copy) -> Target {
        let whole = self.lookup_exact(path, name, accept);
        if !matches!(whole, Target::Unresolved | Target::Missing { .. }) {
            return whole;
        }
        // `track.volume`, `kinds/transport.playing`: the part before the field.
        let base = base_name(name);
        if base == name { whole } else { self.lookup_exact(path, base, accept) }
    }

    fn lookup_exact(&self, path: &Path, name: &str, accept: impl Fn(&Path, &Def) -> bool + Copy) -> Target {
        let Some(file) = self.files.get(path) else { return Target::Unresolved };
        if let Some((namespace, base)) = split_qualified(name) {
            // Natives such as `ui/style` are flat names with a slash.
            if self.natives.contains_key(name) {
                return Target::Native(name.to_string());
            }
            let alias = file.imports.iter().find(|import| import.alias.as_deref() == Some(namespace));
            let module = alias.map_or(namespace, |import| import.module.as_str());
            return match self.find_among(module, base, accept) {
                Some(target) => target,
                None if self.modules.contains_key(module) => {
                    Target::Missing { module: module.to_string(), name: base.to_string() }
                }
                None if module == IMPLICIT_MODULE || CORE_NAMESPACES.contains(&module) => self.lookup_flat(path, base, accept),
                None if alias.is_some() || module.contains('.') => Target::UnknownModule(module.to_string()),
                None => Target::UnknownAlias(module.to_string()),
            };
        }
        // The last definition wins, as it does when the file is evaluated.
        let own = file.defs.iter().enumerate().rev().find(|(_, def)| {
            def.name == name && accept(path, def)
        });
        if let Some((index, _)) = own {
            return Target::Def(path.to_path_buf(), index);
        }
        if let Some((module, _)) = &file.module
            && let Some(target) = self.find_among(module, name, accept)
        {
            return target;
        }
        for import in &file.imports {
            if import.refers.iter().any(|(refer, _)| refer == name) {
                return self.find_among(&import.module, name, accept).unwrap_or(Target::Missing {
                    module: import.module.clone(),
                    name: name.to_string(),
                });
            }
        }
        self.lookup_flat(path, name, accept)
    }

    fn lookup_flat(&self, path: &Path, name: &str, accept: impl Fn(&Path, &Def) -> bool) -> Target {
        if let Some((form, _, _)) = SPECIAL_FORMS.iter().find(|(form, _, _)| *form == name) {
            return Target::Special(form);
        }
        let flat = self.flat.get(name).into_iter().flatten();
        let shared = |at: &PathBuf| !is_panel(at) || at == path;
        for (at, index) in flat.clone().filter(|(at, _)| shared(at)) {
            if accept(at, &self.files[at].defs[*index]) {
                return Target::Def(at.clone(), *index);
            }
        }
        if self.natives.contains_key(name) || HOST_GLOBALS.contains(&name) {
            return Target::Native(name.to_string());
        }
        Target::Unresolved
    }

    pub fn resolve(&self, path: &Path, r: &Ref) -> Target {
        match r.local {
            Some(local) => Target::Local(local),
            None => self.lookup(path, &r.name),
        }
    }

    pub fn def(&self, target: &Target) -> Option<&Def> {
        match target {
            Target::Def(path, index) => self.files.get(path)?.defs.get(*index),
            _ => None,
        }
    }

    /// The target of whatever is at `offset`: a use, a definition's own
    /// name, or a name in an import or export list.
    pub fn target_at(&self, path: &Path, offset: usize) -> Option<(Span, Target)> {
        let file = self.files.get(path)?;
        let hit = |span: Span| span.0 <= offset && offset <= span.1;
        if let Some((_, r)) = file.ref_at(offset)
            && r.name.len() == r.span.1 - r.span.0
        {
            return Some((base_span(r), self.resolve(path, r)));
        }
        if let Some(index) = file.defs.iter().position(|def| hit(def.span) && self.is_real(path, def)) {
            return Some((file.defs[index].span, Target::Def(path.to_path_buf(), index)));
        }
        if let Some(index) = file.locals.iter().position(|local| hit(local.span)) {
            return Some((file.locals[index].span, Target::Local(index)));
        }
        if let Some((name, span)) = file.exports.iter().find(|(_, span)| hit(*span)) {
            return Some((*span, self.lookup(path, name)));
        }
        file.imports.iter().find_map(|import| {
            let (name, span) = import.refers.iter().find(|(_, span)| hit(*span))?;
            Some((*span, self.find_in_module(&import.module, name)?))
        })
    }

    /// Every place `target` is used, its definition included when asked.
    pub fn references(&self, origin: &Path, target: &Target, declaration: bool) -> Vec<(PathBuf, Span)> {
        let mut out = Vec::new();
        if let Target::Local(index) = target {
            let file = &self.files[origin];
            out.extend(file.refs.iter().filter(|r| r.local == Some(*index)).map(|r| (origin.to_path_buf(), base_span(r))));
            if declaration {
                out.push((origin.to_path_buf(), file.locals[*index].span));
            }
        } else {
            let name = match target {
                Target::Def(..) => self.def(target).map(|def| def.name.clone()),
                Target::Native(name) => Some(name.clone()),
                _ => None,
            };
            let Some(name) = name else { return out };
            // Reading a name resolves to the last of its definitions in a
            // file, so a redefined one is matched by file and name.
            let same = |found: &Target| match (found, target) {
                (Target::Def(a, _), Target::Def(b, _)) => a == b && self.def(found).is_some_and(|def| def.name == name),
                _ => found == target,
            };
            for (path, file) in &self.files {
                for r in &file.refs {
                    if r.local.is_none() && r.name.contains(&name) && same(&self.lookup(path, &r.name)) {
                        out.push((path.clone(), base_span(r)));
                    }
                }
                let refers = file.imports.iter().flat_map(|import| &import.refers);
                for (listed, span) in file.exports.iter().chain(refers) {
                    if *listed == name && same(&self.lookup(path, listed)) {
                        out.push((path.clone(), *span));
                    }
                }
            }
            if let (true, Target::Def(path, index)) = (declaration, target) {
                out.push((path.clone(), self.files[path].defs[*index].span));
            }
        }
        out.sort();
        out.dedup();
        out
    }

    fn kind_defs(&self) -> impl Iterator<Item = (&PathBuf, &Def)> {
        self.files.iter().flat_map(|(path, file)| {
            file.defs.iter().filter(|def| def.kind == DefKind::Kind).map(move |def| (path, def))
        })
    }

    /// Fields that `name.` can be followed by, with the kind that has each.
    /// The kind is the one `name` names or `local` was built by; when that
    /// is unknown, every kind's fields are offered.
    pub fn fields_of(&self, path: &Path, name: &str, local: Option<&Local>) -> Vec<(&PathBuf, &Def, usize)> {
        let wanted = match local {
            Some(local) => local.init_head.as_deref(),
            None => Some(name),
        };
        let known = wanted
            .and_then(|name| self.def(&self.lookup(path, name)))
            .filter(|def| def.kind == DefKind::Kind);
        self.kind_defs()
            .filter(|(_, def)| known.is_none_or(|known| std::ptr::eq(known, *def)))
            .flat_map(|(path, def)| (0..def.fields.len()).map(move |index| (path, def, index)))
            .collect()
    }

    pub fn diagnostics(&self, path: &Path) -> Vec<Diagnostic> {
        let Some(file) = self.files.get(path) else { return Vec::new() };
        let mut out: Vec<Diagnostic> = file
            .errors
            .iter()
            .map(|e| Diagnostic { span: (e.start, e.end), severity: Severity::Error, message: e.message.clone() })
            .collect();
        let mut report = |span, severity, message| out.push(Diagnostic { span, severity, message });

        for (name, span) in &file.exports {
            if !file.defs.iter().any(|def| def.name == *name) {
                // A macro that builds the name from parts would define it
                // unseen, so this is only as sure as the file is plain.
                report(*span, Severity::Warning, format!("`{name}` is exported but not defined in this file"));
            }
        }
        for import in &file.imports {
            if !self.modules.contains_key(&import.module) {
                if !CORE_NAMESPACES.contains(&import.module.as_str()) {
                    report(import.span, Severity::Warning, format!("no file declares module `{}`", import.module));
                }
                continue;
            }
            for (name, span) in &import.refers {
                match self.find_in_module(&import.module, name) {
                    None => report(*span, Severity::Error, format!("`{}` does not define `{name}`", import.module)),
                    Some(Target::Def(at, _)) if !self.is_exported(&at, name) => {
                        report(*span, Severity::Error, format!("`{}` does not export `{name}`", import.module));
                    }
                    _ => {}
                }
            }
        }
        let in_macro = self.inside_macros(path, file);
        for (r, in_macro) in file.refs.iter().zip(in_macro) {
            if r.quiet || in_macro {
                continue;
            }
            let span = base_span(r);
            let target = self.resolve(path, r);
            match &target {
                Target::Unresolved if REMOVED_HOST_NAMESPACES.contains(&base_name(&r.name)) => {
                    report(span, Severity::Error, format!("`{}` was removed; read the eseq.kinds instance fields", r.name));
                }
                // Spelled `eseq.vanilla/x` on purpose: the host defines these
                // as it loads panels and scripts.
                Target::Unresolved if split_qualified(&r.name).is_some() => {}
                Target::Unresolved => {
                    report(span, Severity::Warning, format!("`{}` is not defined", base_name(&r.name)));
                }
                Target::UnknownAlias(alias) => report(
                    span,
                    Severity::Error,
                    format!("`{alias}` is not an import alias here; add `(import … :as {alias})`"),
                ),
                Target::UnknownModule(module) => {
                    report(span, Severity::Warning, format!("no file declares module `{module}`"));
                }
                Target::Missing { module, name } => {
                    report(span, Severity::Warning, format!("`{module}` does not define `{name}`"));
                }
                Target::Native(name) if self.natives.get(name).is_some_and(|native| native.removed) => {
                    report(span, Severity::Error, self.natives[name].doc.clone());
                }
                Target::Def(at, index) => {
                    let def = &self.files[at].defs[*index];
                    if at != path
                        && let Some((module, _)) = &self.files[at].module
                        && split_qualified(&r.name).is_some()
                        && file.module.as_ref().is_none_or(|(own, _)| own != module)
                        && !self.is_exported(at, &def.name)
                    {
                        report(span, Severity::Warning, format!("`{}` is private to `{module}`", def.name));
                    }
                    if let (Some(given), Some((least, most))) = (r.args, def.arity)
                        && r.name.ends_with(def.name.as_str())
                        && (given < least || most.is_some_and(|most| given > most))
                    {
                        let takes = match most {
                            Some(most) if most == least => format!("{least}"),
                            Some(most) => format!("{least} to {most}"),
                            None => format!("at least {least}"),
                        };
                        report(span, Severity::Warning, format!("`{}` takes {takes} argument(s), got {given}: {}", def.name, def.signature));
                    }
                }
                _ => {}
            }
        }
        out.sort_by_key(|d| d.span);
        out.dedup();
        out
    }

    /// For each of the file's uses, whether it sits in the arguments of a user macro, which may bind
    /// names or treat them as data. The stdlib's (core/init.lisp) do not.
    fn inside_macros(&self, path: &Path, file: &FileIndex) -> Vec<bool> {
        let is_macro = |call: &Ref| {
            call.local.is_none()
                && !matches!(call.name.as_str(), "when" | "unless" | "toggle!" | "cond")
                && self.def(&self.lookup(path, &call.name)).is_some_and(|def| def.kind == DefKind::Macro)
        };
        // A call comes before its arguments, so its own answer is ready.
        let mut inside = Vec::with_capacity(file.refs.len());
        let mut covers: Vec<Option<bool>> = vec![None; file.refs.len()];
        for r in &file.refs {
            inside.push(r.parent.is_some_and(|at| {
                *covers[at].get_or_insert_with(|| inside[at] || is_macro(&file.refs[at]))
            }));
        }
        inside
    }
}

/// `t.volume` → `t`; `eseq.kinds/transport.playing` → `eseq.kinds/transport`.
pub fn base_name(name: &str) -> &str {
    let from = split_qualified(name).map_or(0, |(namespace, _)| namespace.len() + 1);
    match name[from..].find('.') {
        Some(0) | None => name,
        Some(dot) => &name[..from + dot],
    }
}

fn base_span(r: &Ref) -> Span {
    (r.span.0, r.span.0 + base_name(&r.name).len())
}

/// `visited` holds real paths, so a symlink back up the tree ends there.
fn lisp_files(dir: &Path, visited: &mut HashSet<PathBuf>, out: &mut Vec<(PathBuf, SystemTime)>) {
    if !std::fs::canonicalize(dir).is_ok_and(|real| visited.insert(real)) {
        return;
    }
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        // `versions/` holds past revisions of user instruments.
        if name.starts_with('.') || matches!(name.as_str(), "target" | "node_modules" | "versions") {
            continue;
        }
        let Ok(meta) = std::fs::metadata(&path) else { continue };
        if meta.is_dir() {
            lisp_files(&path, visited, out);
        } else if name.ends_with(".lisp") && !is_dgenlisp(&path) {
            out.push((path, meta.modified().unwrap_or(SystemTime::UNIX_EPOCH)));
        }
    }
}
