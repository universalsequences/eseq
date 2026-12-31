//! Lisp package manifests and validation.
//!
//! A package is a source repository installed beneath `~/.eseq.d/packages`.
//! Its manifest owns one author-scoped module prefix and declares every
//! external asset needed before its Lisp can be put on the module load path.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Deserializer, Serialize};
use sha2::{Digest, Sha256};

use crate::modules::{inspect_exports, is_valid_module_name};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PackageManifest {
    /// Distribution identity (`author/name`).
    pub name: String,
    #[serde(deserialize_with = "deserialize_version")]
    pub version: String,
    /// Package identities required by this package. Version selection is
    /// deliberately deferred; dependencies are identity-only in format v1.
    #[serde(default)]
    pub deps: Vec<String>,
    /// Module evaluated by consumers as the package entry point. Optional:
    /// a content-only pack (instruments, effects, samples, no Lisp) has no
    /// entry, and a package whose `src/` is a library of modules may leave
    /// it out too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry: Option<String>,
    #[serde(default, alias = "assets")]
    pub external_assets: Vec<ExternalAsset>,
    /// Instance kinds this package's modules define with `def-kind`
    /// (instance-kinds spec §8.1). Declared here so the Packages tab can offer
    /// `New <kind>` before any code is evaluated.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kinds: Vec<PackageKind>,
    /// Optional descriptive tags for filtering in the Packages browser
    /// (e.g. `["sequencer", "p-lock"]`, `["skins"]`, `["samples"]`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
}

/// One `kinds` entry of a package manifest: a kind name and the module whose
/// `def-kind` defines it. The kind id is `<package name>:<name>`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PackageKind {
    pub name: String,
    pub module: String,
    /// The graph `def-sequencer` name `module` published before it declared
    /// this kind, if it did. Project migration (instance-kinds spec §10)
    /// turns a project-owned `(import module)` into one instance of the kind
    /// that keeps that sequencer's id (`stable_sequencer_id(name)`), so its
    /// saved overrides still match. Absent: the kind name is assumed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub legacy_sequencer: Option<String>,
    /// Optional per-kind tags merged with the package's `tags` in the browser.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// `module` needs the editor (it imports views or defines widgets), so a
    /// headless runtime (the scheduler's, an export's) cannot load it. Such
    /// a runtime does not import the module: it registers the kind from the
    /// `def-kind` form's playing slots alone (`:generator` / `:sequencer`,
    /// `:document`, `:routes`), which must then stand on their own: literal
    /// document defaults, and a tick that reaches its code through
    /// `:requires`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub needs_ui: bool,
}

/// Normalize a list of tags: trim, lowercase, drop empty entries, deduplicate
/// preserving order.
pub fn normalize_tags<'a>(tags: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut out = Vec::new();
    for tag in tags {
        let normalized = tag.trim().to_ascii_lowercase();
        if !normalized.is_empty() && !out.contains(&normalized) {
            out.push(normalized);
        }
    }
    out
}

impl PackageManifest {
    /// `<package name>:<kind name>`, the id instances of a declared kind carry.
    pub fn kind_id(&self, kind: &str) -> String {
        format!("{}:{kind}", self.name)
    }

    /// Normalized package-level tags.
    pub fn normalized_tags(&self) -> Vec<String> {
        normalize_tags(self.tags.iter().map(String::as_str))
    }

    /// Effective normalized tags for a declared kind: package tags plus
    /// kind-specific tags, deduplicated preserving order.
    pub fn kind_tags(&self, kind: &PackageKind) -> Vec<String> {
        normalize_tags(
            self.tags
                .iter()
                .chain(kind.tags.iter())
                .map(String::as_str),
        )
    }
}

/// The content directories a package may carry beside `src/`. Each mirrors
/// the same-named factory tree, so a loader that already reads that tree from
/// the factory and user tiers reads it from a package with no per-type code.
pub const PACKAGE_CONTENT_DIRS: &[&str] =
    &["instruments", "effects", "midi-fx", "presets", "samples", "themes"];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExternalAsset {
    /// Package-relative path and user-facing asset name.
    pub name: String,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledPackage {
    pub root: PathBuf,
    /// `<root>/src` when the package ships Lisp modules; `None` for a
    /// content-only pack.
    pub source_root: Option<PathBuf>,
    pub module_prefix: String,
    pub manifest: PackageManifest,
}

impl InstalledPackage {
    /// The package's `<kind>/` content directory when it exists on disk.
    pub fn content_dir(&self, kind: &str) -> Option<PathBuf> {
        let dir = self.root.join(kind);
        dir.is_dir().then_some(dir)
    }

    pub fn instruments_dir(&self) -> Option<PathBuf> {
        self.content_dir("instruments")
    }

    pub fn effects_dir(&self) -> Option<PathBuf> {
        self.content_dir("effects")
    }

    /// Which of [`PACKAGE_CONTENT_DIRS`] this package carries, in that order.
    pub fn content_kinds(&self) -> Vec<&'static str> {
        PACKAGE_CONTENT_DIRS
            .iter()
            .copied()
            .filter(|kind| self.root.join(kind).is_dir())
            .collect()
    }
}

#[derive(Debug, Clone, Default)]
pub struct PackageCatalog {
    packages: BTreeMap<String, InstalledPackage>,
    load_order: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageError {
    pub path: PathBuf,
    pub message: String,
}

impl fmt::Display for PackageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "invalid package '{}': {}",
            self.path.display(),
            self.message
        )
    }
}

impl std::error::Error for PackageError {}

impl PackageCatalog {
    /// Strict scan: any invalid package rejects the whole catalog. Used where
    /// a caller needs a guarantee (installation validates one package with
    /// [`InstalledPackage::load`], tests assert exact error sets).
    pub fn scan(root: impl AsRef<Path>) -> Result<Self, Vec<PackageError>> {
        let (catalog, errors) = Self::scan_reporting(root);
        if errors.is_empty() {
            Ok(catalog)
        } else {
            Err(errors)
        }
    }

    /// Lenient scan for application startup: directories containing a
    /// manifest are package candidates; manifest-free workspaces are ignored.
    /// Invalid packages (and packages whose dependencies are missing or
    /// invalid) are excluded and reported, while every valid package stays
    /// loadable. A broken third-party clone must never take the factory tier
    /// down with it.
    pub fn scan_reporting(root: impl AsRef<Path>) -> (Self, Vec<PackageError>) {
        Self::scan_layered_reporting(&[root.as_ref().to_path_buf()])
    }

    /// Scan package tiers in shadowing order. An identity in an earlier tier
    /// shadows the same identity in later tiers, while dependencies resolve
    /// across the complete selected catalog. Duplicate identities within one
    /// tier remain invalid.
    pub fn scan_layered_reporting(roots: &[PathBuf]) -> (Self, Vec<PackageError>) {
        let mut packages = BTreeMap::new();
        let mut package_tiers = BTreeMap::new();
        let mut errors = Vec::new();
        for (tier, root) in roots.iter().enumerate() {
            let entries = match fs::read_dir(root) {
                Ok(entries) => entries,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    errors.push(package_error(root, error));
                    continue;
                }
            };
            let mut directories = entries
                .filter_map(|entry| entry.ok().map(|entry| entry.path()))
                .filter(|path| {
                    path.is_dir()
                        && !is_hidden(path)
                        && path.join("manifest.json").is_file()
                })
                .collect::<Vec<_>>();
            directories.sort();

            for directory in directories {
                match InstalledPackage::load(&directory) {
                    Ok(package) => match package_tiers.get(&package.manifest.name) {
                        Some(existing_tier) if *existing_tier == tier => {
                            errors.push(PackageError {
                                path: directory,
                                message: format!(
                                    "duplicate package identity `{}`",
                                    package.manifest.name
                                ),
                            });
                        }
                        Some(_) => {}
                        None => {
                            package_tiers.insert(package.manifest.name.clone(), tier);
                            packages.insert(package.manifest.name.clone(), package);
                        }
                    },
                    Err(error) => errors.push(error),
                }
            }
        }

        // Exclude packages with missing dependencies, cascading so that a
        // package depending on an excluded package is excluded too.
        loop {
            let names = packages.keys().cloned().collect::<BTreeSet<_>>();
            let missing = packages
                .iter()
                .find_map(|(name, package)| {
                    package
                        .manifest
                        .deps
                        .iter()
                        .find(|dependency| !names.contains(*dependency))
                        .map(|dependency| (name.clone(), dependency.clone()))
                });
            let Some((name, dependency)) = missing else {
                break;
            };
            let package = packages.remove(&name).expect("package present");
            errors.push(PackageError {
                path: package.root.join("manifest.json"),
                message: format!("dependency `{dependency}` is not installed"),
            });
        }
        let mut load_order = packages.keys().cloned().collect::<Vec<_>>();
        load_order.sort_by(|left, right| {
            package_tiers
                .get(left)
                .cmp(&package_tiers.get(right))
                .then_with(|| left.cmp(right))
        });
        (Self { packages, load_order }, errors)
    }

    pub fn packages(&self) -> &BTreeMap<String, InstalledPackage> {
        &self.packages
    }

    pub fn module_roots(&self) -> Vec<(PathBuf, String)> {
        self.ordered()
            .filter_map(|package| {
                package
                    .source_root
                    .clone()
                    .map(|root| (root, package.module_prefix.clone()))
            })
            .collect()
    }

    /// The installed package whose owned namespace contains `module`.
    pub fn package_for_module(&self, module: &str) -> Option<&InstalledPackage> {
        self.ordered().find(|package| {
            module == package.module_prefix
                || module.starts_with(&format!("{}.", package.module_prefix))
        })
    }

    /// Installed packages in load order: earlier tiers first, then by name.
    pub fn ordered(&self) -> impl Iterator<Item = &InstalledPackage> {
        self.load_order
            .iter()
            .filter_map(|name| self.packages.get(name))
    }
}

impl InstalledPackage {
    pub fn load(root: impl AsRef<Path>) -> Result<Self, PackageError> {
        let root = root.as_ref().to_path_buf();
        let manifest_path = root.join("manifest.json");
        let bytes =
            fs::read(&manifest_path).map_err(|error| package_error(&manifest_path, error))?;
        let manifest: PackageManifest =
            serde_json::from_slice(&bytes).map_err(|error| PackageError {
                path: manifest_path.clone(),
                message: error.to_string(),
            })?;
        let module_prefix =
            validate_package_name(&manifest.name).map_err(|message| PackageError {
                path: manifest_path.clone(),
                message,
            })?;
        if manifest.version.trim().is_empty() {
            return Err(PackageError {
                path: manifest_path,
                message: "version must not be empty".into(),
            });
        }
        for dependency in &manifest.deps {
            validate_package_name(dependency).map_err(|message| PackageError {
                path: root.join("manifest.json"),
                message: format!("invalid dependency `{dependency}`: {message}"),
            })?;
        }
        if let Some(entry) = &manifest.entry {
            if !entry.starts_with(&format!("{module_prefix}.")) {
                return Err(PackageError {
                    path: root.join("manifest.json"),
                    message: format!(
                        "entry module `{entry}` is outside owned namespace `{module_prefix}`"
                    ),
                });
            }
        }
        let mut kind_names = BTreeSet::new();
        for kind in &manifest.kinds {
            let valid_name = !kind.name.is_empty()
                && kind
                    .name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'));
            if !valid_name {
                return Err(PackageError {
                    path: manifest_path.clone(),
                    message: format!("invalid kind name `{}`", kind.name),
                });
            }
            if !kind_names.insert(kind.name.clone()) {
                return Err(PackageError {
                    path: manifest_path.clone(),
                    message: format!("kind `{}` is declared twice", kind.name),
                });
            }
            if !kind.module.starts_with(&format!("{module_prefix}.")) {
                return Err(PackageError {
                    path: manifest_path.clone(),
                    message: format!(
                        "kind `{}` module `{}` is outside owned namespace `{module_prefix}`",
                        kind.name, kind.module
                    ),
                });
            }
        }
        let source_root = root.join("src");
        let source_root = if source_root.is_dir() {
            validate_modules(&source_root, &module_prefix, manifest.entry.as_deref())?;
            Some(source_root)
        } else {
            // A content-only pack needs no Lisp, but an entry module promises
            // one, and a package with nothing at all is a mistake, not a pack.
            if let Some(entry) = &manifest.entry {
                return Err(PackageError {
                    path: source_root,
                    message: format!(
                        "missing src directory (entry module `{entry}` needs one)"
                    ),
                });
            }
            let has_content = PACKAGE_CONTENT_DIRS
                .iter()
                .any(|kind| root.join(kind).is_dir());
            if !has_content {
                return Err(PackageError {
                    path: source_root,
                    message: format!(
                        "missing src directory and no content directory ({})",
                        PACKAGE_CONTENT_DIRS.join(", ")
                    ),
                });
            }
            None
        };
        for asset in &manifest.external_assets {
            verify_asset(&root, asset)?;
        }
        Ok(Self {
            root,
            source_root,
            module_prefix,
            manifest,
        })
    }
}

/// Validate `author/name` and return its owned Lisp module prefix
/// (`author.name`). Core namespaces and unscoped names can never be claimed.
pub fn validate_package_name(name: &str) -> Result<String, String> {
    let Some((author, package)) = name.split_once('/') else {
        return Err("name must be author-scoped (`author/name`)".into());
    };
    if package.contains('/') || !valid_segment(author) || !valid_segment(package) {
        return Err("author and package must be non-empty ASCII identifier segments".into());
    }
    let prefix = format!("{author}.{package}");
    if !is_valid_module_name(&prefix) || prefix.starts_with("eseq.") {
        return Err("package cannot claim a reserved core namespace".into());
    }
    Ok(prefix)
}

fn valid_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn validate_modules(
    source_root: &Path,
    prefix: &str,
    entry: Option<&str>,
) -> Result<(), PackageError> {
    let mut files = Vec::new();
    collect_lisp_files(source_root, &mut files)?;
    let mut modules = BTreeSet::new();
    for path in files {
        let source = fs::read_to_string(&path).map_err(|error| package_error(&path, error))?;
        let (module, _) = inspect_exports(&source).map_err(|message| PackageError {
            path: path.clone(),
            message,
        })?;
        let Some(module) = module else {
            return Err(PackageError {
                path,
                message: "package Lisp files must declare a module".into(),
            });
        };
        if !module.starts_with(&format!("{prefix}.")) {
            return Err(PackageError {
                path,
                message: format!("module `{module}` is outside package namespace `{prefix}`"),
            });
        }
        if !modules.insert(module.clone()) {
            return Err(PackageError {
                path,
                message: format!("duplicate module `{module}`"),
            });
        }
    }
    if let Some(entry) = entry {
        if !modules.contains(entry) {
            return Err(PackageError {
                path: source_root.to_path_buf(),
                message: format!("entry module `{entry}` was not found under src"),
            });
        }
    }
    Ok(())
}

fn collect_lisp_files(directory: &Path, files: &mut Vec<PathBuf>) -> Result<(), PackageError> {
    let entries = fs::read_dir(directory).map_err(|error| package_error(directory, error))?;
    for entry in entries {
        let entry = entry.map_err(|error| package_error(directory, error))?;
        let path = entry.path();
        let file_type = entry
            .file_type()
            .map_err(|error| package_error(&path, error))?;
        if file_type.is_symlink() {
            continue;
        }
        if file_type.is_dir() {
            collect_lisp_files(&path, files)?;
        } else if path.extension().and_then(|value| value.to_str()) == Some("lisp") {
            files.push(path);
        }
    }
    files.sort();
    Ok(())
}

fn verify_asset(root: &Path, asset: &ExternalAsset) -> Result<(), PackageError> {
    if asset.sha256.len() != 64 || !asset.sha256.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(PackageError {
            path: root.join("manifest.json"),
            message: format!("asset `{}` has an invalid SHA-256", asset.name),
        });
    }
    let relative = Path::new(&asset.name);
    if relative.is_absolute()
        || relative.components().any(|part| {
            matches!(
                part,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return Err(PackageError {
            path: root.join("manifest.json"),
            message: format!("asset `{}` is not a safe package-relative path", asset.name),
        });
    }
    let path = root.join(relative);
    let mut file = fs::File::open(&path).map_err(|error| PackageError {
        path: path.clone(),
        message: if error.kind() == std::io::ErrorKind::NotFound {
            format!("required external asset `{}` is missing", asset.name)
        } else {
            error.to_string()
        },
    })?;
    let mut digest = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| package_error(&path, error))?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
    }
    let actual = format!("{:x}", digest.finalize());
    if !actual.eq_ignore_ascii_case(&asset.sha256) {
        return Err(PackageError {
            path,
            message: format!(
                "asset `{}` hash mismatch: expected {}, got {actual}",
                asset.name, asset.sha256
            ),
        });
    }
    Ok(())
}

fn deserialize_version<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    match value {
        serde_json::Value::String(value) => Ok(value),
        serde_json::Value::Number(value) => Ok(value.to_string()),
        _ => Err(serde::de::Error::custom(
            "version must be a string or number",
        )),
    }
}

fn is_hidden(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with('.'))
}

fn package_error(path: impl AsRef<Path>, error: impl fmt::Display) -> PackageError {
    PackageError {
        path: path.as_ref().to_path_buf(),
        message: error.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(tag: &str) -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("eseqlisp-package-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn package_manifest_enforces_namespace_and_assets() {
        let root = temp_root("valid");
        let package = root.join("acid-tools");
        fs::create_dir_all(package.join("src")).unwrap();
        fs::write(
            package.join("src/ui.lisp"),
            "(module alec.acid-tools.ui)\n(export panel)\n(def panel 1)",
        )
        .unwrap();
        fs::write(package.join("impulse.wav"), b"asset").unwrap();
        let hash = format!("{:x}", Sha256::digest(b"asset"));
        fs::write(
            package.join("manifest.json"),
            format!(
                r#"{{
            "name": "alec/acid-tools", "version": "1.2.0", "entry": "alec.acid-tools.ui",
            "external_assets": [{{"name": "impulse.wav", "sha256": "{hash}"}}]
        }}"#
            ),
        )
        .unwrap();
        let catalog = PackageCatalog::scan(&root).expect("valid catalog");
        assert_eq!(
            catalog.module_roots(),
            vec![(package.join("src"), "alec.acid-tools".into())]
        );
    }

    #[test]
    fn manifest_kinds_parse_resolve_and_validate() {
        let root = temp_root("kinds");
        let package = root.join("neural");
        fs::create_dir_all(package.join("src")).unwrap();
        fs::write(package.join("src/seq.lisp"), "(module alec.neural.seq)").unwrap();
        fs::write(
            package.join("manifest.json"),
            r#"{"name":"alec/neural","version":"1","entry":"alec.neural.seq",
                "kinds":[{"name":"neural","module":"alec.neural.seq"}]}"#,
        )
        .unwrap();
        let catalog = PackageCatalog::scan(&root).expect("kinds manifest is valid");
        let installed = catalog
            .package_for_module("alec.neural.seq")
            .expect("module resolves to its package");
        assert_eq!(installed.manifest.name, "alec/neural");
        assert_eq!(
            installed.manifest.kinds,
            vec![PackageKind {
                name: "neural".into(),
                module: "alec.neural.seq".into(),
                legacy_sequencer: None,
                tags: Vec::new(),
                needs_ui: false,
            }]
        );
        assert_eq!(installed.manifest.kind_id("neural"), "alec/neural:neural");
        assert!(catalog.package_for_module("alec.neuralx.seq").is_none());

        // A kind module outside the owned namespace, or a duplicate kind,
        // rejects the manifest.
        for kinds in [
            r#"[{"name":"neural","module":"bob.other.seq"}]"#,
            r#"[{"name":"neural","module":"alec.neural.seq"},{"name":"neural","module":"alec.neural.seq"}]"#,
            r#"[{"name":"a:b","module":"alec.neural.seq"}]"#,
        ] {
            fs::write(
                package.join("manifest.json"),
                format!(r#"{{"name":"alec/neural","version":"1","kinds":{kinds}}}"#),
            )
            .unwrap();
            assert!(InstalledPackage::load(&package).is_err(), "{kinds} must be rejected");
        }
    }

    #[test]
    fn content_only_package_needs_no_src_or_entry() {
        let root = temp_root("content-only");
        let package = root.join("drums");
        fs::create_dir_all(package.join("instruments/kick")).unwrap();
        fs::write(package.join("instruments/kick/dsp.lisp"), "(out 0)").unwrap();
        fs::write(
            package.join("manifest.json"),
            r#"{"name":"alec/drums","version":"1"}"#,
        )
        .unwrap();
        let catalog = PackageCatalog::scan(&root).expect("content-only pack is valid");
        let installed = &catalog.packages()["alec/drums"];
        assert_eq!(installed.source_root, None);
        assert_eq!(installed.manifest.entry, None);
        assert_eq!(installed.instruments_dir(), Some(package.join("instruments")));
        assert_eq!(installed.effects_dir(), None);
        assert_eq!(installed.content_kinds(), vec!["instruments"]);
        assert!(catalog.module_roots().is_empty());

        // An entry module without src is a broken package, not a pack.
        fs::write(
            package.join("manifest.json"),
            r#"{"name":"alec/drums","version":"1","entry":"alec.drums.main"}"#,
        )
        .unwrap();
        let errors = PackageCatalog::scan(&root).expect_err("entry without src");
        assert!(errors[0].to_string().contains("missing src directory"));

        // Nothing at all is rejected too.
        let empty = root.join("empty");
        fs::create_dir_all(&empty).unwrap();
        fs::write(empty.join("manifest.json"), r#"{"name":"alec/empty","version":"1"}"#).unwrap();
        fs::write(package.join("manifest.json"), r#"{"name":"alec/drums","version":"1"}"#).unwrap();
        let errors = PackageCatalog::scan(&root).expect_err("empty package");
        assert_eq!(errors.len(), 1);
        assert!(errors[0].to_string().contains("no content directory"));
    }

    #[test]
    fn package_reports_missing_assets_instead_of_becoming_loadable() {
        let root = temp_root("missing-asset");
        let package = root.join("pack");
        fs::create_dir_all(package.join("src")).unwrap();
        fs::write(package.join("src/main.lisp"), "(module alec.pack.main)").unwrap();
        fs::write(package.join("manifest.json"), r#"{
            "name":"alec/pack", "version":1, "entry":"alec.pack.main",
            "assets":[{"name":"samples/kick.wav","sha256":"0000000000000000000000000000000000000000000000000000000000000000"}]
        }"#).unwrap();
        let errors = PackageCatalog::scan(&root).expect_err("missing asset must reject package");
        assert!(errors.iter().any(|error| {
            error
                .to_string()
                .contains("required external asset `samples/kick.wav` is missing")
        }));
    }

    #[test]
    fn lenient_scan_keeps_valid_packages_and_reports_invalid_ones() {
        let root = temp_root("lenient");
        let good = root.join("good");
        fs::create_dir_all(good.join("src")).unwrap();
        fs::write(good.join("src/main.lisp"), "(module alec.good.main)").unwrap();
        fs::write(
            good.join("manifest.json"),
            r#"{"name":"alec/good","version":"1","entry":"alec.good.main"}"#,
        )
        .unwrap();
        // Broken manifest, plus a chain whose root dependency is missing:
        // leaf -> mid -> absent. Both links must cascade out of the catalog.
        fs::create_dir_all(root.join("broken")).unwrap();
        fs::write(root.join("broken/manifest.json"), "not json").unwrap();
        for (dir, name, dep) in [
            ("mid", "alec/mid", "alec/absent"),
            ("leaf", "alec/leaf", "alec/mid"),
        ] {
            let package = root.join(dir);
            fs::create_dir_all(package.join("src")).unwrap();
            let module = format!("alec.{dir}.main");
            fs::write(
                package.join("src/main.lisp"),
                format!("(module {module})"),
            )
            .unwrap();
            fs::write(
                package.join("manifest.json"),
                format!(r#"{{"name":"{name}","version":"1","entry":"{module}","deps":["{dep}"]}}"#),
            )
            .unwrap();
        }

        let (catalog, errors) = PackageCatalog::scan_reporting(&root);
        assert_eq!(
            catalog.packages().keys().collect::<Vec<_>>(),
            vec!["alec/good"],
            "only the valid dependency-complete package stays loadable"
        );
        assert_eq!(errors.len(), 3, "broken manifest + both cascading dep exclusions");
        assert!(errors.iter().any(|e| e.to_string().contains("`alec/absent` is not installed")));
        assert!(errors.iter().any(|e| e.to_string().contains("`alec/mid` is not installed")));
    }

    #[test]
    fn catalog_ignores_manifest_free_local_module_workspaces() {
        let root = temp_root("manifest-free-local");
        let local = root.join("local");
        fs::create_dir_all(&local).unwrap();
        fs::write(local.join("euclid.lisp"), "(module my.euclid)").unwrap();

        let (catalog, errors) = PackageCatalog::scan_reporting(&root);
        assert!(catalog.packages().is_empty());
        assert!(errors.is_empty());

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn layered_catalog_resolves_dependencies_across_package_tiers() {
        let root = temp_root("layered");
        let user = root.join("user");
        let factory = root.join("factory");
        for (package_root, identity, module, deps) in [
            (
                user.join("alec.app"),
                "alec/app",
                "alec.app.main",
                r#", "deps":["alec/base"]"#,
            ),
            (
                factory.join("alec.base"),
                "alec/base",
                "alec.base.main",
                "",
            ),
        ] {
            fs::create_dir_all(package_root.join("src")).unwrap();
            fs::write(
                package_root.join("src/main.lisp"),
                format!("(module {module})"),
            )
            .unwrap();
            fs::write(
                package_root.join("manifest.json"),
                format!(
                    r#"{{"name":"{identity}","version":"1","entry":"{module}"{deps}}}"#
                ),
            )
            .unwrap();
        }

        let (catalog, errors) =
            PackageCatalog::scan_layered_reporting(&[user.clone(), factory.clone()]);
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(
            catalog.module_roots(),
            vec![
                (user.join("alec.app/src"), "alec.app".into()),
                (factory.join("alec.base/src"), "alec.base".into()),
            ]
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn package_cannot_publish_another_authors_module() {
        let root = temp_root("namespace");
        let package = root.join("pack");
        fs::create_dir_all(package.join("src")).unwrap();
        fs::write(package.join("src/main.lisp"), "(module bob.stolen.main)").unwrap();
        fs::write(
            package.join("manifest.json"),
            r#"{"name":"alec/pack","version":"1","entry":"alec.pack.main"}"#,
        )
        .unwrap();
        let errors = PackageCatalog::scan(&root).expect_err("foreign module must reject package");
        assert!(errors[0].to_string().contains("outside package namespace"));
    }

    #[test]
    fn manifest_and_kind_tags_normalize_and_merge() {
        let manifest: PackageManifest = serde_json::from_value(serde_json::json!({
            "name": "alec/neural",
            "version": "1.0.0",
            "tags": [" Sequencer ", "sequencer", ""],
            "kinds": [
                { "name": "neural", "module": "alec.neural.main" },
                { "name": "cascade", "module": "alec.neural.cascade", "tags": ["P-Lock", "sequencer"] }
            ]
        }))
        .unwrap();
        assert_eq!(manifest.normalized_tags(), vec!["sequencer"]);
        assert_eq!(manifest.kind_tags(&manifest.kinds[0]), vec!["sequencer"]);
        assert_eq!(
            manifest.kind_tags(&manifest.kinds[1]),
            vec!["sequencer", "p-lock"]
        );
    }
}
