/*!
Compile pipeline entry points for DGenLisp effects, plus on-disk source
storage.

`compile_and_load*` run the full pipeline: expand defmacro imports
(`materialize_defmacro_imports`), inject the effect preamble, invoke the
external dgenlisp tool (`compile_lisp*` / `compile_effective_dgen_source_to_dir`),
parse the resulting manifest, and load the dylib — going through `dylib_cache`
unless the uncached variant is used. `CompileResult` bundles the loaded lib +
manifest. Also owns the effects/instruments source directories (`save_effect`,
`list_saved_effects`, `load_effect_source`, ...) and the render-report types
used by offline effect/instrument test rendering in `instrument_compile`.
*/

use super::super::*;

pub struct CompileResult {
    pub manifest: DGenManifest,
    pub lib: LoadedDGenLib,
    pub lease: Option<DylibLease>,
}

#[derive(Clone, Debug)]
pub struct InstrumentRenderOptions {
    pub sample_rate: u32,
    pub block_size: usize,
    pub frames: usize,
    pub midi_note: f32,
    pub velocity: f32,
    pub gate_frames: usize,
    pub voice_index: usize,
    pub param_overrides: Vec<(String, f32)>,
    pub param_events: Vec<InstrumentParamEvent>,
    pub input_overrides: Vec<(usize, f32)>,
}

#[derive(Clone, Debug)]
pub struct InstrumentParamEvent {
    pub frame: usize,
    pub name: String,
    pub value: f32,
}

#[derive(Clone, Debug)]
pub struct InstrumentRenderReport {
    pub frames: usize,
    pub peak: f32,
    pub rms: f32,
    pub mean_abs: f32,
    pub nonzero_frames: usize,
    pub first_nonzero_frame: Option<usize>,
    pub non_finite_samples: usize,
    pub first_non_finite_frame: Option<usize>,
    pub non_finite_state_slots: usize,
    pub first_non_finite_state_slot: Option<usize>,
    pub first_samples: Vec<f32>,
    /// Last frame where any audio output (not `@amp`/modulation) exceeds
    /// -100 dBFS.
    pub last_audible_frame: Option<usize>,
    /// For an `@amp` instrument: the frame after the last nonzero amp flag
    /// sample, i.e. where the host may retire the voice.
    pub amp_off_frame: Option<usize>,
    /// Loudest audio sample at or after `amp_off_frame`: what retiring the
    /// voice there would cut. Should sit at the -100 dB floor.
    pub peak_after_amp_off: Option<f32>,
}

#[derive(Clone, Debug)]
pub struct EffectRenderOptions {
    pub sample_rate: u32,
    pub block_size: usize,
    pub frames: usize,
    pub param_overrides: Vec<(String, f32)>,
    /// Mid-render parameter changes, applied at block granularity (the render
    /// loop splits blocks at event frames, so an event lands exactly on its
    /// frame). Uses the same name resolution as `param_overrides`.
    pub param_events: Vec<InstrumentParamEvent>,
    pub tensor_overrides: Vec<(String, Vec<f32>)>,
    pub input_overrides: Vec<(usize, f32)>,
    /// Sustained sine probes: (input channel, frequency Hz, amplitude). The
    /// first tone on a channel replaces the default probe signal; further
    /// tones on the same channel sum. Applied after `input_overrides`.
    pub input_tones: Vec<(usize, f32, f32)>,
}

#[derive(Clone, Debug)]
pub struct EffectRenderReport {
    pub frames: usize,
    pub peak: f32,
    pub rms: f32,
    pub left_rms: f32,
    pub right_rms: f32,
    pub mean_abs: f32,
    pub diff_rms: f32,
    pub nonzero_frames: usize,
    pub first_nonzero_frame: Option<usize>,
    pub first_samples: Vec<f32>,
    /// Full interleaved L/R output, for tests that need waveform-level
    /// metrics (discontinuity energy, windowed RMS) rather than aggregates.
    pub samples: Vec<f32>,
}

pub fn compile_and_load(source: &str, sample_rate: u32) -> Result<CompileResult, String> {
    compile_and_load_with_asset_base(source, sample_rate, None)
}

pub fn compile_and_load_with_asset_base(
    source: &str,
    sample_rate: u32,
    asset_base: Option<&Path>,
) -> Result<CompileResult, String> {
    compile_and_load_with_origin(source, sample_rate, asset_base, DGenSourceOrigin::Custom)
}

pub fn compile_and_load_with_origin(
    source: &str,
    sample_rate: u32,
    asset_base: Option<&Path>,
    origin: DGenSourceOrigin,
) -> Result<CompileResult, String> {
    let mut result = dylib_cache::global_cache_manager().acquire(
        DGenCompileKind::Effect,
        origin,
        source,
        sample_rate,
        asset_base,
    )?;
    result.manifest.asset_base = asset_base.map(|base| {
        eseqlisp::widget_render::patcher::register_asset_source_root(base)
    });
    Ok(result)
}

pub fn compile_and_load_uncached_with_asset_base(
    source: &str,
    sample_rate: u32,
    asset_base: Option<&Path>,
) -> Result<CompileResult, String> {
    compile_and_load_uncached_with_host_services(
        source,
        sample_rate,
        asset_base,
        dgen_host_services_v1(),
    )
}

pub(in crate::lisp_host) fn compile_and_load_uncached_with_host_services(
    source: &str,
    sample_rate: u32,
    asset_base: Option<&Path>,
    host_services: *const DGenHostServicesV1,
) -> Result<CompileResult, String> {
    let json = compile_lisp_with_asset_base(source, sample_rate, asset_base)?;
    let mut manifest = parse_manifest(&json)?;
    manifest.asset_base = asset_base.map(|base| {
        eseqlisp::widget_render::patcher::register_asset_source_root(base)
    });
    // Uncached path: the subprocess skipped its inline audit, so audit here
    // before the dylib is loaded (impl spec, slice E5).
    crate::lisp_host::dgen::dgen_audit::audit_dylib(&manifest.dylib_path)?;
    let lib = load_dylib_prewarmed_with_host_services(&manifest, host_services)?;
    Ok(CompileResult {
        manifest,
        lib,
        lease: None,
    })
}

// ── Effect library storage ──

use crate::app_paths::{ContentRoot, ContentTier};

/// Split an effect name into its package (when it is a `pkg:author.name/…`
/// id) and its logical path. Effects have no `factory:`/`user:` qualifiers:
/// bare names resolve factory tier first, then user, as they always have.
fn parse_effect_id(name: &str) -> io::Result<(Option<String>, &str)> {
    let trimmed = name.trim_end_matches('/');
    match ContentTier::parse_id(trimmed) {
        Ok(Some((ContentTier::Package(prefix), logical))) => Ok((Some(prefix), logical)),
        Ok(Some((_, logical))) => Ok((None, logical)),
        Ok(None) => Ok((None, trimmed)),
        Err(message) => Err(io::Error::new(io::ErrorKind::InvalidInput, message)),
    }
}

fn package_effect_root<'a>(roots: &'a [ContentRoot], prefix: &str) -> Option<&'a ContentRoot> {
    roots
        .iter()
        .find(|root| root.tier == ContentTier::Package(prefix.to_string()))
}

/// Where a `pkg:` effect name lands when its package is not installed: a
/// hidden, never-listed corner of the user tier, so the path exists to
/// report "missing" against and can never alias a real effect.
fn missing_package_effect_path(roots: &[ContentRoot], prefix: &str, relative: &Path) -> PathBuf {
    roots
        .iter()
        .find(|root| root.tier == ContentTier::User)
        .or_else(|| roots.first())
        .map(|root| root.path.clone())
        .unwrap_or_default()
        .join(".missing-package")
        .join(prefix)
        .join(relative)
}

fn read_only_effect_error(name: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        format!("package effect '{name}' is read-only; fork it before editing"),
    )
}

pub fn save_effect(name: &str, source: &str) -> io::Result<()> {
    if parse_effect_id(name)?.0.is_some() {
        return Err(read_only_effect_error(name));
    }
    let root = crate::app_paths::app_paths().user_effects_dir();
    let path = if name.ends_with('/') {
        root.join(name.trim_end_matches('/')).join("dsp.lisp")
    } else {
        root.join(format!("{name}.lisp"))
    };
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&path, source)
}

pub fn save_effect_ui(name: &str, source: &str) -> io::Result<()> {
    if parse_effect_id(name)?.0.is_some() {
        return Err(read_only_effect_error(name));
    }
    let path = crate::app_paths::app_paths()
        .user_effects_dir()
        .join(name.trim_end_matches('/'))
        .join("ui.lisp");
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&path, source)
}

pub fn list_saved_effects() -> Vec<String> {
    list_saved_effects_in_roots(&crate::app_paths::app_paths().effect_roots())
}

fn list_saved_effects_in_roots(roots: &[ContentRoot]) -> Vec<String> {
    fn collect(dir: &Path, root: &Path, out: &mut Vec<String>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("");
            if name.starts_with('.') {
                continue;
            }
            if path.is_dir() {
                if path.join("dsp.lisp").exists() {
                    if let Ok(rel) = path.strip_prefix(root) {
                        out.push(rel.to_string_lossy().replace('\\', "/"));
                    }
                    // A folder effect owns everything beneath it (captures,
                    // research snapshots, helper Lisp); none of it is an effect.
                    continue;
                }
                collect(&path, root, out);
            } else if path.extension().map(|ext| ext == "lisp").unwrap_or(false) {
                let file_stem = path
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .unwrap_or("");
                if matches!(file_stem, "dsp" | "ui") {
                    continue;
                }
                if let Ok(rel) = path.strip_prefix(root) {
                    let without_ext = rel.with_extension("");
                    out.push(without_ext.to_string_lossy().replace('\\', "/"));
                }
            }
        }
    }

    let mut names = Vec::new();
    for root in roots {
        if root.tier.is_package() {
            // Package effects list under their qualified id so the browser and
            // the picker hand back a name that resolves into that package.
            let mut package_names = Vec::new();
            collect(&root.path, &root.path, &mut package_names);
            names.extend(package_names.into_iter().map(|name| root.tier.qualify(&name)));
        } else {
            collect(&root.path, &root.path, &mut names);
        }
    }
    names.sort();
    names.dedup();
    names
}

/// The tier an effect name resolves in: the package it is qualified with,
/// or `None` for the factory/user library.
pub fn effect_package(name: &str) -> Option<String> {
    parse_effect_id(name).ok().and_then(|(package, _)| package)
}

pub fn load_effect_source(name: &str) -> io::Result<String> {
    let path = effect_source_path(name);
    std::fs::read_to_string(&path)
}

pub fn load_effect_ui_source(name: &str) -> io::Result<String> {
    std::fs::read_to_string(effect_ui_path(name))
}

pub fn effect_source_path(name: &str) -> PathBuf {
    let paths = crate::app_paths::app_paths();
    effect_source_path_in_roots_with_fallback(
        &paths.effect_roots(),
        paths.dev_effect_fixtures_dir().as_deref(),
        name,
    )
}

fn exact_effect_source_in_root(root: &Path, logical: &str, trailing_slash: bool) -> Option<PathBuf> {
    let trimmed = logical.trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    let path = if trailing_slash {
        root.join(trimmed).join("dsp.lisp")
    } else {
        let folder_dsp = root.join(trimmed).join("dsp.lisp");
        if folder_dsp.exists() {
            folder_dsp
        } else {
            root.join(format!("{trimmed}.lisp"))
        }
    };
    path.exists().then_some(path)
}

/// Unique leaf-name lookup under `root` for effects moved into folders.
/// Never descends into a folder effect (`dsp.lisp`), so helper Lisp inside
/// another effect can never match. Returns `None` if zero or multiple effects
/// share the leaf name.
fn unique_leaf_effect_source_in_root(root: &Path, logical: &str) -> Option<PathBuf> {
    let trimmed = logical.trim_end_matches('/');
    let basename = Path::new(trimmed)
        .file_name()
        .and_then(|part| part.to_str())
        .filter(|part| !part.is_empty())?;

    fn walk(dir: &Path, basename: &str, matches: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name.starts_with('.') {
                continue;
            }
            if path.is_dir() {
                let dsp = path.join("dsp.lisp");
                if dsp.exists() {
                    if name == basename {
                        matches.push(dsp);
                    }
                    continue;
                }
                walk(&path, basename, matches);
            } else if path.extension().is_some_and(|ext| ext == "lisp") {
                let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
                if !matches!(stem, "dsp" | "ui") && stem == basename {
                    matches.push(path);
                }
            }
        }
    }

    let mut matches = Vec::new();
    walk(root, basename, &mut matches);
    matches.sort_by_key(|path| path.to_string_lossy().to_lowercase());
    matches.dedup();
    (matches.len() == 1).then(|| matches.pop().unwrap())
}

fn validate_effect_relative_dir(path: &str) -> io::Result<PathBuf> {
    let trimmed = path.trim().trim_matches('/');
    let mut relative = PathBuf::new();
    if trimmed.is_empty() {
        return Ok(relative);
    }
    for component in Path::new(trimmed).components() {
        match component {
            std::path::Component::Normal(part) => relative.push(part),
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("invalid effect folder '{path}'"),
                ));
            }
        }
    }
    Ok(relative)
}

pub fn move_saved_effect(name: &str, target_folder: &str) -> io::Result<String> {
    move_saved_effect_with_paths(crate::app_paths::app_paths(), name, target_folder)
}

fn move_saved_effect_with_paths(
    paths: &crate::app_paths::AppPaths,
    name: &str,
    target_folder: &str,
) -> io::Result<String> {
    let (package, logical) = parse_effect_id(name)?;
    if package.is_some() {
        return Err(read_only_effect_error(name));
    }
    if logical.is_empty()
        || Path::new(logical)
            .components()
            .any(|component| !matches!(component, std::path::Component::Normal(_)))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid effect id '{name}'"),
        ));
    }

    let user_root = paths.user_effects_dir();
    let trailing_slash = name.ends_with('/');
    let source = exact_effect_source_in_root(&user_root, logical, trailing_slash)
        .or_else(|| unique_leaf_effect_source_in_root(&user_root, logical));
    let Some(source) = source else {
        let factory_root = paths.effects_dir();
        if exact_effect_source_in_root(&factory_root, logical, trailing_slash).is_some()
            || unique_leaf_effect_source_in_root(&factory_root, logical).is_some()
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("factory effect '{name}' is read-only; fork it before moving"),
            ));
        }
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("effect '{name}' does not exist"),
        ));
    };

    let target_dir = user_root.join(validate_effect_relative_dir(target_folder)?);
    if !target_dir.exists() || !target_dir.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "target effect folder '{}' does not exist",
                target_dir.display()
            ),
        ));
    }
    if target_dir.join("dsp.lisp").exists() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "cannot move an effect into another effect folder",
        ));
    }

    if source.file_name().and_then(|file| file.to_str()) == Some("dsp.lisp") {
        let source_dir = source.parent().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("effect source '{}' has no parent directory", source.display()),
            )
        })?;
        if source_dir.parent() == Some(target_dir.as_path()) {
            return source_dir
                .strip_prefix(&user_root)
                .map(|rel| rel.to_string_lossy().replace('\\', "/"))
                .map_err(|error| io::Error::new(io::ErrorKind::Other, error.to_string()));
        }
        if source_dir == target_dir || target_dir.starts_with(source_dir) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "cannot move an effect folder into itself",
            ));
        }
        let folder_name = source_dir.file_name().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("effect folder '{}' has no name", source_dir.display()),
            )
        })?;
        let dest = target_dir.join(folder_name);
        if dest.exists() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("target effect '{}' already exists", dest.display()),
            ));
        }
        std::fs::rename(source_dir, &dest)?;
        return dest
            .strip_prefix(&user_root)
            .map(|rel| rel.to_string_lossy().replace('\\', "/"))
            .map_err(|error| io::Error::new(io::ErrorKind::Other, error.to_string()));
    }

    if source.parent() == Some(target_dir.as_path()) {
        return source
            .strip_prefix(&user_root)
            .map(|rel| rel.with_extension("").to_string_lossy().replace('\\', "/"))
            .map_err(|error| io::Error::new(io::ErrorKind::Other, error.to_string()));
    }
    let stem = source
        .file_stem()
        .and_then(|stem| stem.to_str())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("effect source '{}' has no file stem", source.display()),
            )
        })?;
    let dest_source = target_dir.join(format!("{stem}.lisp"));
    if dest_source.exists() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("target effect '{}' already exists", dest_source.display()),
        ));
    }
    let sidecar = source.with_file_name(format!("{stem}.layout.json"));
    let sidecar_move = if sidecar.exists() {
        let dest = target_dir.join(format!("{stem}.layout.json"));
        if dest.exists() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("target sidecar '{}' already exists", dest.display()),
            ));
        }
        Some((sidecar, dest))
    } else {
        None
    };
    std::fs::rename(&source, &dest_source)?;
    if let Some((from, to)) = sidecar_move {
        std::fs::rename(from, to)?;
    }
    dest_source
        .strip_prefix(&user_root)
        .map(|rel| rel.with_extension("").to_string_lossy().replace('\\', "/"))
        .map_err(|error| io::Error::new(io::ErrorKind::Other, error.to_string()))
}

fn effect_source_path_in_roots(roots: &[ContentRoot], name: &str) -> PathBuf {
    effect_source_path_in_roots_with_fallback(roots, None, name)
}

fn effect_source_path_in_roots_with_fallback(
    roots: &[ContentRoot],
    fallback_root: Option<&Path>,
    name: &str,
) -> PathBuf {
    if let Ok((Some(prefix), logical)) = parse_effect_id(name) {
        // Package effects never fall through to another tier.
        let Some(root) = package_effect_root(roots, &prefix) else {
            return missing_package_effect_path(
                roots,
                &prefix,
                Path::new(&format!("{logical}.lisp")),
            );
        };
        let folder_dsp = root.path.join(logical).join("dsp.lisp");
        if folder_dsp.exists() || name.ends_with('/') {
            return folder_dsp;
        }
        return root.path.join(format!("{logical}.lisp"));
    }
    let trailing_slash = name.ends_with('/');
    let logical = parse_effect_id(name)
        .ok()
        .map(|(_, logical)| logical)
        .unwrap_or_else(|| name.trim_end_matches('/'));
    for root in roots {
        if let Some(path) = exact_effect_source_in_root(&root.path, logical, trailing_slash) {
            return path;
        }
    }
    // Leaf-name fallback for bare effects moved into a subfolder (keeps older
    // projects working without crossing into package tiers).
    for root in roots.iter().filter(|root| !root.tier.is_package()) {
        if let Some(path) = unique_leaf_effect_source_in_root(&root.path, logical) {
            return path;
        }
    }
    // Dev-only test fixture root resolves strictly behind factory and user tiers.
    if let Some(fallback) = fallback_root {
        if let Some(path) = exact_effect_source_in_root(fallback, logical, trailing_slash)
            .or_else(|| unique_leaf_effect_source_in_root(fallback, logical))
        {
            return path;
        }
    }
    roots[0].path.join(format!("{name}.lisp"))
}

pub fn effect_ui_path(name: &str) -> PathBuf {
    let paths = crate::app_paths::app_paths();
    effect_ui_path_in_roots_with_fallback(
        &paths.effect_roots(),
        paths.dev_effect_fixtures_dir().as_deref(),
        name,
    )
}

fn effect_ui_path_in_roots(roots: &[ContentRoot], name: &str) -> PathBuf {
    effect_ui_path_in_roots_with_fallback(roots, None, name)
}

fn effect_ui_path_in_roots_with_fallback(
    roots: &[ContentRoot],
    fallback_root: Option<&Path>,
    name: &str,
) -> PathBuf {
    if let Ok((Some(prefix), logical)) = parse_effect_id(name) {
        let relative = Path::new(logical).join("ui.lisp");
        return match package_effect_root(roots, &prefix) {
            Some(root) => root.path.join(relative),
            None => missing_package_effect_path(roots, &prefix, &relative),
        };
    }
    let trimmed = name.trim_end_matches('/');
    let relative = Path::new(trimmed).join("ui.lisp");
    if let Some(found) = roots
        .iter()
        .map(|root| root.path.join(&relative))
        .find(|path| path.exists())
    {
        return found;
    }
    let resolved_source = effect_source_path_in_roots_with_fallback(roots, fallback_root, name);
    if resolved_source.file_name().and_then(|file| file.to_str()) == Some("dsp.lisp") {
        let sibling_ui = resolved_source.with_file_name("ui.lisp");
        if sibling_ui.exists() {
            return sibling_ui;
        }
    }
    roots
        .iter()
        .find(|root| root.tier == ContentTier::Factory)
        .or_else(|| roots.first())
        .map(|root| root.path.clone())
        .unwrap_or_default()
        .join(relative)
}

#[cfg(test)]
mod package_effect_tests {
    use super::*;

    fn temp_root(tag: &str) -> PathBuf {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("eseq-package-effects-{tag}-{unique}"));
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    fn write_folder_effect(root: &Path, name: &str) {
        let dir = root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("dsp.lisp"), "(out (in 1) 1)").unwrap();
        std::fs::write(dir.join("ui.lisp"), "(def ui 1)").unwrap();
    }

    fn roots(root: &Path) -> Vec<ContentRoot> {
        vec![
            ContentRoot { tier: ContentTier::Factory, path: root.join("factory") },
            ContentRoot { tier: ContentTier::User, path: root.join("user") },
            ContentRoot {
                tier: ContentTier::Package("alec.fx".into()),
                path: root.join("packages/alec.fx/effects"),
            },
        ]
    }

    #[test]
    fn lisp_files_inside_a_folder_effect_are_not_listed_as_effects() {
        let root = temp_root("folder-contents");
        let roots = roots(&root);
        write_folder_effect(&roots[1].path, "channel");
        let effect = roots[1].path.join("channel");
        std::fs::write(effect.join("capture.lisp"), "(out (in 1) 1)").unwrap();
        let snapshots = effect.join("research/snapshots");
        std::fs::create_dir_all(&snapshots).unwrap();
        std::fs::write(snapshots.join("0a4df8e569fe.lisp"), "(out (in 1) 1)").unwrap();
        std::fs::write(roots[1].path.join("flat.lisp"), "(out (in 1) 1)").unwrap();

        assert_eq!(
            list_saved_effects_in_roots(&roots),
            vec!["channel".to_string(), "flat".into()]
        );
    }

    #[test]
    fn package_effects_list_qualified_and_resolve_only_in_their_package() {
        let root = temp_root("resolve");
        let roots = roots(&root);
        write_folder_effect(&roots[0].path, "comp");
        write_folder_effect(&roots[1].path, "comp");
        write_folder_effect(&roots[2].path, "comp");
        write_folder_effect(&roots[2].path, "chains/verb");
        std::fs::write(roots[2].path.join("flat.lisp"), "(out (in 1) 1)").unwrap();

        let mut names = list_saved_effects_in_roots(&roots);
        names.sort();
        assert_eq!(
            names,
            vec![
                "comp".to_string(),
                "pkg:alec.fx/chains/verb".into(),
                "pkg:alec.fx/comp".into(),
                "pkg:alec.fx/flat".into(),
            ],
            "library names stay bare, package names carry their qualifier"
        );

        // The same bare name resolves factory-first as always; the package
        // id resolves into the package and nowhere else.
        assert_eq!(
            effect_source_path_in_roots(&roots, "comp"),
            roots[0].path.join("comp/dsp.lisp")
        );
        assert_eq!(
            effect_source_path_in_roots(&roots, "pkg:alec.fx/comp"),
            roots[2].path.join("comp/dsp.lisp")
        );
        assert_eq!(
            effect_source_path_in_roots(&roots, "pkg:alec.fx/chains/verb/"),
            roots[2].path.join("chains/verb/dsp.lisp")
        );
        assert_eq!(
            effect_source_path_in_roots(&roots, "pkg:alec.fx/flat"),
            roots[2].path.join("flat.lisp")
        );
        assert_eq!(
            effect_ui_path_in_roots(&roots, "pkg:alec.fx/comp"),
            roots[2].path.join("comp/ui.lisp")
        );

        // A package effect missing from its package never borrows the user
        // or factory copy of the same name.
        let missing = effect_source_path_in_roots(&roots, "pkg:alec.fx/nope");
        assert!(missing.starts_with(&roots[2].path));
        assert!(!missing.exists());
        // An uninstalled package lands in a hidden, never-listed corner.
        let uninstalled = effect_source_path_in_roots(&roots, "pkg:nobody.pack/comp");
        assert!(uninstalled.starts_with(roots[1].path.join(".missing-package")));
        assert!(!uninstalled.exists());
        assert_eq!(effect_package("pkg:alec.fx/comp"), Some("alec.fx".into()));
        assert_eq!(effect_package("comp"), None);

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn package_effects_are_read_only() {
        let error = save_effect("pkg:alec.fx/comp/", "(out 0)").unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        let error = save_effect_ui("pkg:alec.fx/comp", "(def ui 1)").unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        // Malformed package ids are rejected, not written somewhere odd.
        assert_eq!(
            save_effect("pkg:no-slash", "(out 0)").unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }

    #[test]
    fn flat_effects_in_subfolders_keep_relative_path() {
        let root = temp_root("flat-subfolder");
        let roots = roots(&root);
        let analog = roots[1].path.join("Analog");
        std::fs::create_dir_all(&analog).unwrap();
        std::fs::write(analog.join("tape.lisp"), "(out (in 1) 1)").unwrap();
        write_folder_effect(&roots[1].path, "Analog/Neve1073");

        assert_eq!(
            list_saved_effects_in_roots(&roots),
            vec!["Analog/Neve1073".to_string(), "Analog/tape".into()]
        );
        assert_eq!(
            effect_source_path_in_roots(&roots, "Analog/tape"),
            analog.join("tape.lisp")
        );
        assert_eq!(
            effect_source_path_in_roots(&roots, "Analog/Neve1073"),
            roots[1].path.join("Analog/Neve1073/dsp.lisp")
        );

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn moved_effects_resolve_dsp_and_ui_via_unique_leaf_fallback() {
        let root = temp_root("leaf-fallback");
        let roots = roots(&root);
        write_folder_effect(&roots[1].path, "Analog/Neve1073");
        write_folder_effect(&roots[1].path, "Analog/Dup");
        write_folder_effect(&roots[1].path, "Vintage/Dup");
        // Helper lisp inside another effect must never match leaf fallback.
        std::fs::write(
            roots[1].path.join("Analog/Neve1073/helper.lisp"),
            "(def helper 1)",
        )
        .unwrap();

        assert_eq!(
            effect_source_path_in_roots(&roots, "Neve1073"),
            roots[1].path.join("Analog/Neve1073/dsp.lisp")
        );
        assert_eq!(
            effect_ui_path_in_roots(&roots, "Neve1073"),
            roots[1].path.join("Analog/Neve1073/ui.lisp")
        );
        // Ambiguous leaf across two folders does not guess.
        assert!(!effect_source_path_in_roots(&roots, "Dup").exists());
        // Helper file inside an effect folder is ignored.
        assert!(!effect_source_path_in_roots(&roots, "helper").exists());

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn move_saved_effect_moves_user_effects_and_refuses_readonly_tiers() {
        let root = temp_root("move-effect");
        let paths = crate::app_paths::AppPaths::dev(
            root.join("crates/sequencer"),
            root.clone(),
            root.join("user"),
        );
        std::fs::create_dir_all(paths.effects_dir()).unwrap();
        std::fs::create_dir_all(paths.user_effects_dir().join("Analog")).unwrap();
        write_folder_effect(&paths.effects_dir(), "factory-only");
        write_folder_effect(&paths.user_effects_dir(), "Neve1073");
        std::fs::write(paths.user_effects_dir().join("flat.lisp"), "(out (in 1) 1)").unwrap();

        let moved = move_saved_effect_with_paths(&paths, "Neve1073", "Analog").unwrap();
        assert_eq!(moved, "Analog/Neve1073");
        assert!(paths.user_effects_dir().join("Analog/Neve1073/dsp.lisp").exists());
        assert!(!paths.user_effects_dir().join("Neve1073").exists());

        // Moving into the folder it already lives in is a no-op.
        let same = move_saved_effect_with_paths(&paths, "Analog/Neve1073", "Analog").unwrap();
        assert_eq!(same, "Analog/Neve1073");

        // Flat .lisp effect moves cleanly too.
        let moved_flat = move_saved_effect_with_paths(&paths, "flat", "Analog").unwrap();
        assert_eq!(moved_flat, "Analog/flat");
        assert!(paths.user_effects_dir().join("Analog/flat.lisp").exists());

        // Cannot move into another effect folder (one containing dsp.lisp).
        let into_effect =
            move_saved_effect_with_paths(&paths, "Analog/flat", "Analog/Neve1073").unwrap_err();
        assert_eq!(into_effect.kind(), io::ErrorKind::InvalidInput);

        // Factory and package effects are read-only.
        assert_eq!(
            move_saved_effect_with_paths(&paths, "factory-only", "Analog")
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(
            move_saved_effect_with_paths(&paths, "pkg:alec.fx/comp", "Analog")
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );

        std::fs::remove_dir_all(root).unwrap();
    }
}

// ── Editor flow ──

pub fn edit_text(initial: &str) -> io::Result<String> {
    let dir = std::env::temp_dir();
    let path = dir.join("sequencer_lisp_edit.lisp");
    std::fs::write(&path, initial)?;

    let editor = std::env::var("VISUAL")
        .or_else(|_| std::env::var("EDITOR"))
        .unwrap_or_else(|_| "vim".to_string());

    let status = std::process::Command::new(&editor)
        .arg(&path)
        .stdin(std::process::Stdio::inherit())
        .stdout(std::process::Stdio::inherit())
        .stderr(std::process::Stdio::inherit())
        .status()?;

    if !status.success() {
        return Err(io::Error::new(
            io::ErrorKind::Other,
            format!("editor exited with status: {status}"),
        ));
    }

    std::fs::read_to_string(&path)
}

// ── Compile ──

pub(crate) fn output_dir() -> PathBuf {
    crate::app_paths::app_paths().dgen_scratch_dir()
}

pub fn dgenlisp_tool_path() -> PathBuf {
    crate::app_paths::app_paths().dgenlisp_tool()
}

pub fn compile_lisp(source: &str, sample_rate: u32) -> Result<String, String> {
    compile_lisp_with_asset_base(source, sample_rate, None)
}

pub fn compile_lisp_with_asset_base(
    source: &str,
    sample_rate: u32,
    asset_base: Option<&Path>,
) -> Result<String, String> {
    let dir = output_dir();
    let seq = COMPILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    // Include the pid: concurrent test processes share output_dir() and each
    // starts COMPILE_COUNTER at 0, so a bare counter collides across them.
    let dylib_name = format!("effect_{}_{}", std::process::id(), seq);
    let effective_source = effective_dgen_source(DGenCompileKind::Effect, source, sample_rate)?;
    compile_effective_dgen_source_to_dir(
        DGenCompileKind::Effect,
        &effective_source,
        sample_rate,
        asset_base,
        &dir,
        &dylib_name,
    )
}

pub(crate) fn materialize_defmacro_imports(source: &str) -> Result<String, String> {
    eseqlisp::defmacro_library::materialize_with_default_library(source)
        .map_err(|error| error.to_string())
}

pub(crate) fn effective_dgen_source(
    kind: DGenCompileKind,
    source: &str,
    sample_rate: u32,
) -> Result<String, String> {
    let source = materialize_defmacro_imports(source)?;
    let preamble = match kind {
        DGenCompileKind::Effect => effect_preamble(sample_rate),
        DGenCompileKind::Instrument => instrument_preamble(sample_rate),
    };
    Ok(format!("{preamble}\n\n{source}"))
}

/// DGenLisp's `mod` validator only sees top-level `(param ...)` declarations,
/// so a param declared inside a `defmacro` body breaks any `(mod name)` that
/// references it — even from the same body. Params are host-global either
/// way, so standalone param forms are hoisted out of macro bodies (deduped by
/// name) before invoking the compiler. This runs on the temp compile copy
/// only; the persisted patch source keeps params inside their macros, so the
/// patch editor's macro views are unchanged. The hoist is verbatim byte-range
/// surgery on source spans — untouched text (comments, number formatting like
/// `@modulator 1`) is preserved exactly.
pub(crate) fn hoist_defmacro_params(source: &str) -> String {
    use eseqlisp::parser::{Expr, ExprKind, Parser, SourceSpan, SpannedASTParser};

    fn head_is(items: &[Expr], name: &str) -> bool {
        matches!(items.first(), Some(Expr { kind: ExprKind::Symbol(head), .. }) if head == name)
    }

    fn standalone_param_name(expr: &Expr) -> Option<&str> {
        let ExprKind::List(items) = &expr.kind else {
            return None;
        };
        if !head_is(items, "param") {
            return None;
        }
        match items.get(1) {
            Some(Expr {
                kind: ExprKind::Symbol(name),
                ..
            }) => Some(name),
            _ => None,
        }
    }

    let Ok(tokens) = Parser::new(source.to_string()).parse_spanned() else {
        return source.to_string();
    };
    let Ok(exprs) = SpannedASTParser::new(tokens).parse() else {
        return source.to_string();
    };

    let mut declared: std::collections::HashSet<String> = exprs
        .iter()
        .filter_map(|expr| standalone_param_name(expr).map(str::to_string))
        .collect();
    // Insertions keyed by the owning defmacro's start byte: hoisted params
    // land immediately above their macro, after everything that precedes it
    // (the preamble's @modulator inputs must stay ahead of @mod params).
    let mut insertions: Vec<(usize, String)> = Vec::new();
    let mut removals: Vec<SourceSpan> = Vec::new();
    for expr in &exprs {
        let ExprKind::List(items) = &expr.kind else {
            continue;
        };
        if !head_is(items, "defmacro") || items.len() < 3 {
            continue;
        }
        let macro_start = expr.origin.primary_span.start_byte;
        let mut hoisted = String::new();
        for form in &items[3..] {
            let Some(name) = standalone_param_name(form) else {
                continue;
            };
            let span = form.origin.primary_span.clone();
            if span.end_byte > source.len() || span.start_byte >= span.end_byte {
                continue;
            }
            if declared.insert(name.to_string()) {
                hoisted.push_str(&source[span.start_byte..span.end_byte]);
                hoisted.push('\n');
            }
            removals.push(span);
        }
        if !hoisted.is_empty() {
            insertions.push((macro_start, hoisted));
        }
    }
    if removals.is_empty() {
        return source.to_string();
    }

    enum Splice {
        Insert(String),
        Remove(usize),
    }
    let mut events: Vec<(usize, Splice)> = insertions
        .into_iter()
        .map(|(pos, text)| (pos, Splice::Insert(text)))
        .chain(
            removals
                .into_iter()
                .map(|span| (span.start_byte, Splice::Remove(span.end_byte))),
        )
        .collect();
    events.sort_by_key(|(pos, _)| *pos);
    let mut out = String::new();
    let mut cursor = 0;
    for (pos, splice) in events {
        out.push_str(&source[cursor..pos]);
        match splice {
            Splice::Insert(text) => {
                out.push_str(&text);
                cursor = pos;
            }
            Splice::Remove(end) => {
                cursor = end;
            }
        }
    }
    out.push_str(&source[cursor..]);
    out
}

/// Final source transform immediately before invoking DGenLisp. External
/// tool flows such as Patch Learn must use this too; handing them the editor
/// source directly omits both the instrument preamble and this hoisting pass.
pub(crate) fn finalize_effective_dgen_source(effective_source: &str) -> String {
    hoist_defmacro_params(effective_source)
}

pub(crate) fn compile_effective_dgen_source_to_dir(
    kind: DGenCompileKind,
    effective_source: &str,
    sample_rate: u32,
    asset_base: Option<&Path>,
    dir: &Path,
    dylib_name: &str,
) -> Result<String, String> {
    compile_effective_dgen_source_to_dir_with_voices(
        kind,
        effective_source,
        sample_rate,
        asset_base,
        dir,
        dylib_name,
        super::dylib_cache::DGEN_INSTRUMENT_VOICES,
    )
}

/// As [`compile_effective_dgen_source_to_dir`], with an explicit instrument
/// `--voices`: the number of scratch slices in the image's file-scope statics.
/// Plugin export compiles with more slices than the app's 16 because every
/// instance of one exported plugin shares the image (docs/plugin-export-spec.md §6).
pub(crate) fn compile_effective_dgen_source_to_dir_with_voices(
    kind: DGenCompileKind,
    effective_source: &str,
    sample_rate: u32,
    asset_base: Option<&Path>,
    dir: &Path,
    dylib_name: &str,
    instrument_voices: usize,
) -> Result<String, String> {
    let source_for_report = effective_source;
    let (compiler_source, latency_samples) = super::effect_latency::prepare(
        effective_source, sample_rate, kind == DGenCompileKind::Effect,
    )?;
    let (compiler_source, tail_sleep) = super::effect_latency::prepare_tail_sleep(
        &compiler_source, kind == DGenCompileKind::Effect,
    )?;
    let effective_source = finalize_effective_dgen_source(&compiler_source);
    let effective_source = super::dylib_cache::rewrite_library_asset_references(
        &effective_source,
        asset_base,
    )?;
    std::fs::create_dir_all(dir).map_err(|e| format!("Failed to create output dir: {e}"))?;
    let source_name = match kind {
        DGenCompileKind::Effect => "effect",
        DGenCompileKind::Instrument => "instrument",
    };
    let src_path = dir.join(format!("{dylib_name}.lisp"));
    std::fs::write(&src_path, &effective_source)
        .map_err(|e| format!("Failed to write source: {e}"))?;
    // A shared output dir (the uncached compile paths) can hold a previous
    // run's report under a reused name; never attribute it to this compile.
    let shapes_report_path = super::compile_report::shapes_report_path(dir, dylib_name);
    let _ = std::fs::remove_file(&shapes_report_path);

    // The stage is mandatory on every host. In particular, omitting this on
    // Linux makes DGenLisp silently select /usr/bin/clang and destroys the
    // reproducibility guarantee of the generated audio binary.
    let toolchain_root = crate::app_paths::app_paths().dgen_toolchain_root_checked()?;
    // Same hard-error contract for the compiler itself: it is fetched by lock
    // (scripts/fetch_dgenlisp.sh), never tracked, so its absence must name
    // the fetch command instead of surfacing as a spawn failure.
    let tool_path = crate::app_paths::app_paths().dgenlisp_tool_checked()?;
    let mut command = std::process::Command::new(&tool_path);
    command
        .args(["compile", src_path.to_str().unwrap()])
        .args(["-o", dir.to_str().unwrap()])
        .args(["--name", dylib_name])
        .args(["--sample-rate", &sample_rate.to_string()]);
    command.arg("--toolchain-root").arg(&toolchain_root);
    command
        // The host audits the artifact itself (dgen_audit.rs); DGenLisp's
        // inline shell audit would reintroduce the nm/otool (Command Line
        // Tools) dependency this path must not have.
        .arg("--skip-inline-audit");
    if kind == DGenCompileKind::Instrument {
        command.args(["--voices", &instrument_voices.to_string()]);
    }
    let effective_asset_base = super::dylib_cache::effective_asset_base(asset_base);
    command.arg("--asset-base").arg(&effective_asset_base);
    let output = command
        .output()
        .map_err(|e| format!("Failed to run DGenLisp: {e}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let mut error = format!("{}{}", stderr, stdout);
        // A compiler crash (a Swift trap) prints nothing; an empty error
        // reaches the editor as no message at all, so say what happened.
        if error.trim().is_empty() {
            error = describe_silent_dgenlisp_failure(&output.status);
        }
        log_dgenlisp_compile_failure(source_name, &src_path, &error, &effective_source);
        // Shapes before the error + the failed form, for the patch editor
        // (spec §4). Keyed by the source this function was handed — what
        // `dgen_compile_failure_report` recomputes from the caller's source.
        if let Some(report) = super::compile_report::read_shapes_report(dir, dylib_name) {
            super::compile_report::record_failed_compile_report(source_for_report, report);
        }
        return Err(error);
    }
    super::compile_report::forget_failed_compile_report(source_for_report);

    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let manifest = super::effect_latency::annotate_manifest(&stdout, latency_samples, tail_sleep)?;
    // Persist the same host manifest returned to both cached and uncached
    // callers. The compiler's original manifest has no host declarations.
    std::fs::write(dir.join(format!("{dylib_name}.json")), &manifest)
        .map_err(|e| format!("Failed to write host manifest: {e}"))?;
    log_dgenlisp_compile_manifest(source_name, &src_path, &manifest);
    Ok(manifest)
}

/// The error for a DGenLisp run that failed without printing anything.
fn describe_silent_dgenlisp_failure(status: &std::process::ExitStatus) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return format!(
                "DGenLisp crashed (signal {signal}) without an error message; this is a compiler bug"
            );
        }
    }
    match status.code() {
        Some(code) if code > 128 => format!(
            "DGenLisp crashed (signal {}) without an error message; this is a compiler bug",
            code - 128
        ),
        Some(code) => format!("DGenLisp failed (exit {code}) without an error message"),
        None => "DGenLisp failed without an error message".to_string(),
    }
}

// ── Parse manifest ──

pub(in crate::lisp_host) fn parse_dgen_param_span(param: &serde_json::Value) -> usize {
    const DEFAULT_DGEN_PARAM_SPAN: usize = 1;
    const MAX_DGEN_PARAM_SPAN: usize = 64;

    [
        "cellSpan",
        "vectorWidth",
        "cellWidth",
        "laneWidth",
        "laneCount",
        "span",
        "width",
    ]
    .iter()
    .find_map(|key| param.get(*key).and_then(|value| value.as_u64()))
    .map(|span| span as usize)
    .filter(|span| *span > 0)
    .unwrap_or(DEFAULT_DGEN_PARAM_SPAN)
    .min(MAX_DGEN_PARAM_SPAN)
}

#[cfg(test)]
mod hoist_tests {
    use super::hoist_defmacro_params;

    #[test]
    fn hoists_macro_body_params_to_top_level() {
        let source = "(defmacro reverb123 (input)\n  (param xyz @min 0.3 @max 8 @mod true @mod-mode additive)\n  (def m (mod xyz))\n  (* input m))\n(def sig (in 1))\n(out (reverb123 sig) 1)";
        let hoisted = hoist_defmacro_params(source);
        let first_form = hoisted.lines().next().unwrap();
        assert!(
            first_form.starts_with("(param xyz"),
            "param should hoist above the macro:\n{hoisted}"
        );
        assert!(
            first_form.contains("@mod-mode additive"),
            "param attrs must survive the hoist:\n{hoisted}"
        );
        let macro_form_start = hoisted.find("(defmacro").unwrap();
        assert!(
            !hoisted[macro_form_start..].contains("(param xyz"),
            "macro body must no longer declare the param:\n{hoisted}"
        );
        assert!(
            hoisted.contains("(mod xyz)"),
            "the mod reference stays in the body:\n{hoisted}"
        );
    }

    #[test]
    fn duplicate_names_hoist_once() {
        let source = "(param xyz @min 0 @max 1)\n(defmacro a (x) (param xyz @min 0 @max 1) (* x (mod xyz)))\n(def sig (in 1))\n(out (a sig) 1)";
        let hoisted = hoist_defmacro_params(source);
        assert_eq!(
            hoisted.matches("(param xyz").count(),
            1,
            "already-declared params drop from the body without re-hoisting:\n{hoisted}"
        );
    }

    #[test]
    fn sources_without_macro_params_pass_through_verbatim() {
        let source =
            "; comment survives\n(param xyz @min 0 @max 1)\n(def sig (in 1))\n(out sig 1)\n";
        assert_eq!(hoist_defmacro_params(source), source);
    }
}

#[cfg(all(test, unix))]
mod silent_failure_tests {
    use super::describe_silent_dgenlisp_failure;
    use std::os::unix::process::ExitStatusExt;

    #[test]
    fn a_silent_compiler_crash_still_explains_itself() {
        // Killed by SIGTRAP (a Swift trap), and the shell's 128+5 spelling.
        let trapped = describe_silent_dgenlisp_failure(&std::process::ExitStatus::from_raw(5));
        assert!(trapped.contains("crashed (signal 5)"), "{trapped}");
        let exited = describe_silent_dgenlisp_failure(&std::process::ExitStatus::from_raw(133 << 8));
        assert!(exited.contains("crashed (signal 5)"), "{exited}");
        let plain = describe_silent_dgenlisp_failure(&std::process::ExitStatus::from_raw(1 << 8));
        assert!(plain.contains("exit 1"), "{plain}");
    }
}
