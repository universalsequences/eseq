use std::path::{Path, PathBuf};

use sequencer::agent::forms::{bracket_problem, code_only, resolve_module_file, user_module_roots};
use sequencer::agent::verify::{verify_sources, ArtifactKind, VerifyMode};
use sequencer::app_paths::ContentTier;

fn main() {
    if let Err(error) = run(std::env::args().skip(1).collect()) {
        eprintln!("eseq: {error}");
        std::process::exit(1);
    }
}

const USAGE: &str = "usage: eseq run
       eseq run -noui [FILE]
       eseq paths
       eseq lisp run FILE...
       eseq generate SCRIPT.lisp [DIR]
       eseq modal solve SPEC.json OUT.modes.json
       eseq authoring seed [DIR]
       eseq authoring skill
       eseq instrument check DIR_OR_NAME [--no-render]
       eseq instruments find [--all TAGS] [--any TAGS] [--exclude TAGS] [--text WORDS] [--limit N] [--json]
       eseq instruments tags
       eseq effect check DIR_OR_NAME [--no-render]
       eseq sequencer check MODULE [--no-render] [--eval FORM]
       eseq package index [PACKAGE_DIR]
       eseq package install AUTHOR/NAME GIT_URL
       eseq package import PATH_OR_ARCHIVE
       eseq package export AUTHOR/NAME VERSION OUT_DIR (instrument:<name>|effect:<name>|presets:<factory-instrument>)...
       eseq library inventory [--projects] [OUT.json]
       eseq library export OUT.eseqlib [--projects] [--missing-from INVENTORY.json]
       eseq library import FILE.eseqlib [--dry-run]
       eseq samples sync [DB_PATH]
       eseq samples import [--stems [--no-wait]] [--recipe RECIPE] [--tag TAG]... FILE_OR_DIR...
       eseq stems serve [--once] [--library DIR]
       eseq stems status
       eseq stems pause|resume
       eseq samples songs [QUERY]
       eseq samples title HASH TITLE
       eseq samples delete HASH...";

/// A core VM (no app, no UI) whose imports resolve like the app's: local
/// modules, installed packages, then factory content (`eseq.modal`).
fn core_vm() -> eseqlisp::vm::VM {
    let mut vm = eseqlisp::vm::VM::new(Vec::new());
    eseqlisp::vm::register_core_natives(&mut vm);
    eseqlisp::vm::register_math_natives(&mut vm);
    sequencer::lisp_host::register_modal_natives(&mut vm);
    let (roots, _) = sequencer::app_paths::app_paths().module_load_roots();
    vm.source_manager.set_scoped_module_load_roots(roots);
    vm
}

/// Generate an instrument from a script whose last value is a program (an
/// `eseq.modal` patch, or any eseq.gen program) into DIR, by default the user
/// instrument folder under the instrument's name. Writes dsp.lisp, ui.lisp
/// and instrument.json.
fn generate(script: &str, dir: Option<&String>) -> Result<(), String> {
    let path = PathBuf::from(script);
    let source =
        std::fs::read_to_string(&path).map_err(|error| format!("{}: {error}", path.display()))?;
    let mut vm = core_vm();
    let instrument = sequencer::lisp_host::generate_instrument(&mut vm, path.clone(), &source)
        .map_err(|errors| format!("{}:\n  {}", path.display(), errors.join("\n  ")))?;
    let dir = match dir {
        Some(dir) => PathBuf::from(dir),
        None => sequencer::app_paths::app_paths().user_instruments_dir().join(&instrument.name),
    };
    instrument.write_to(&dir)?;
    println!("wrote {}", dir.display());
    Ok(())
}

/// Compute a finite-element solid's modes from a JSON spec and write the
/// "eseq-modes" v1 document (see `sequencer::modal_fe`).
fn solve_modal(spec_path: &str, out: &str) -> Result<(), String> {
    let (spec, solid, stats) = sequencer::modal_fe::solve_file(Path::new(spec_path))?;
    let ms = |d: std::time::Duration| d.as_secs_f64() * 1e3;
    println!(
        "mesh: {} nodes, {} elements, {} blocked, {} DOFs, envelope {} entries{}",
        stats.nodes,
        stats.elements,
        stats.blocked_nodes,
        stats.dofs,
        stats.envelope,
        if stats.dropped_cells > 0 {
            format!(" ({} loose voxel cells dropped)", stats.dropped_cells)
        } else {
            String::new()
        }
    );
    println!(
        "time: mesh {:.0} ms, assemble {:.0} ms, factor {:.0} ms, eigen {:.0} ms ({} Lanczos steps), total {:.0} ms",
        ms(stats.mesh_time),
        ms(stats.assemble_time),
        ms(stats.factor_time),
        ms(stats.eigen_time),
        stats.lanczos_steps,
        ms(stats.total_time)
    );
    if stats.converged < spec.modes {
        eprintln!("eseq: only {} of {} modes converged", stats.converged, spec.modes);
    }
    let shown: Vec<String> = solid.freqs.iter().take(12).map(|f| format!("{f:.2}")).collect();
    println!(
        "{} modes, mass {:.4} kg, Hz: {}{}",
        solid.freqs.len(),
        solid.mass,
        shown.join(" "),
        if solid.freqs.len() > 12 { " ..." } else { "" }
    );
    std::fs::write(out, solid.to_json(&spec)).map_err(|error| format!("{out}: {error}"))?;
    println!(
        "wrote {out} ({} surface points, {} triangles, spec {})",
        solid.point_count(),
        solid.triangle_count(),
        &sequencer::modal_fe::spec_hash(&spec)[..12]
    );
    Ok(())
}

/// Evaluate eseqlisp files in order in one core VM (no app, no UI) and print
/// the last file's value when it is a string. Generator scripts build source
/// as data and write it with `(write-text-file path text)`; relative paths
/// resolve against the current directory. Only this CLI registers that
/// native, so app UI code cannot write files.
fn run_lisp(files: &[String]) -> Result<(), String> {
    use eseqlisp::vm::Value;
    use sequencer::lisp_host::ScriptHost;
    let mut vm = core_vm();
    vm.register_native("write-text-file", |args| match args.as_slice() {
        [Value::String(path), Value::String(text)] => {
            let path = PathBuf::from(path);
            if let Some(parent) = path.parent().filter(|parent| !parent.as_os_str().is_empty()) {
                if let Err(error) = std::fs::create_dir_all(parent) {
                    eprintln!("eseq: write-text-file {}: {error}", path.display());
                    return Value::Nil;
                }
            }
            match std::fs::write(&path, text) {
                Ok(()) => Value::String(path.display().to_string()),
                Err(error) => {
                    eprintln!("eseq: write-text-file {}: {error}", path.display());
                    Value::Nil
                }
            }
        }
        _ => Value::Nil,
    });
    let mut last = None;
    for file in files {
        let path = PathBuf::from(file);
        let source = std::fs::read_to_string(&path)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        last = vm.eval_at(path, &source).map_err(|lines| lines.join("\n"))?;
    }
    if let Some(Value::String(text)) = last {
        print!("{text}");
    }
    Ok(())
}

/// Audition rate for `check`; matches the default device rate.
const CHECK_SAMPLE_RATE: u32 = 48_000;

fn run(args: Vec<String>) -> Result<(), String> {
    // Select the bundle layout when running from ESeq.app/Contents/MacOS.
    // Without this the lazy accessor falls back to the build machine's
    // checkout paths.
    sequencer::app_paths::init()
        .map_err(|error| format!("failed to resolve application paths: {error}"))?;
    match args.as_slice() {
        [command] if command == "run" => run_app(false, None),
        [command, flag, file @ ..]
            if command == "run" && is_noui_flag(flag) && file.len() <= 1 =>
        {
            run_app(true, file.first())
        }
        // The pre-`run` spelling, kept for scripts and muscle memory.
        [flag, file @ ..] if is_noui_flag(flag) && file.len() <= 1 => {
            eprintln!("eseq: `eseq {flag}` is deprecated; use `eseq run -noui`");
            run_app(true, file.first())
        }
        [paths] if paths == "paths" => print_paths(),
        [instruments, find, flags @ ..] if instruments == "instruments" && find == "find" => {
            find_sounds(flags)
        }
        [instruments, tags] if instruments == "instruments" && tags == "tags" => list_sound_tags(),
        [lisp, run, files @ ..] if lisp == "lisp" && run == "run" && !files.is_empty() => {
            run_lisp(files)
        }
        [generate_cmd, script, dir @ ..] if generate_cmd == "generate" && dir.len() <= 1 => {
            generate(script, dir.first())
        }
        // The spelling from before generators were generic.
        [modal, emit, script, dir @ ..] if modal == "modal" && emit == "emit" && dir.len() <= 1 => {
            eprintln!("eseq: `eseq modal emit` is now `eseq generate`");
            generate(script, dir.first())
        }
        [modal, solve, spec, out] if modal == "modal" && solve == "solve" => solve_modal(spec, out),
        [authoring, seed, dir @ ..] if authoring == "authoring" && seed == "seed" && dir.len() <= 1 => {
            let paths = sequencer::app_paths::app_paths();
            paths
                .ensure_user_tier()
                .map_err(|error| format!("failed to initialize user content directories: {error}"))?;
            let root = dir.first().map(PathBuf::from).unwrap_or_else(|| paths.user_data_root());
            let cli = sequencer::authoring_kit::eseq_cli_path();
            for outcome in sequencer::authoring_kit::seed(paths, &root, &cli)
                .map_err(|error| format!("failed to write the authoring guide: {error}"))?
            {
                match outcome {
                    sequencer::authoring_kit::SeedOutcome::Written(path) => {
                        println!("wrote {}", path.display())
                    }
                    sequencer::authoring_kit::SeedOutcome::KeptUserFile(path) => {
                        println!("kept  {} (user-edited)", path.display())
                    }
                }
            }
            Ok(())
        }
        [authoring, skill] if authoring == "authoring" && skill == "skill" => {
            let paths = sequencer::app_paths::app_paths();
            print!(
                "{}",
                sequencer::authoring_kit::skill_md(paths, &sequencer::authoring_kit::eseq_cli_path())
            );
            Ok(())
        }
        [kind, check, target, flags @ ..]
            if (kind == "instrument" || kind == "effect") && check == "check" =>
        {
            let kind = if kind == "instrument" {
                ArtifactKind::Instrument
            } else {
                ArtifactKind::Effect
            };
            let render = match flags {
                [] => true,
                [flag] if flag == "--no-render" => false,
                _ => return Err(USAGE.to_string()),
            };
            check_artifact(kind, target, render)
        }
        [sequencer, check, module, flags @ ..]
            if sequencer == "sequencer" && check == "check" =>
        {
            let mut render = true;
            let mut eval = None;
            let mut rest = flags.iter();
            while let Some(flag) = rest.next() {
                match flag.as_str() {
                    "--no-render" => render = false,
                    "--eval" => eval = Some(rest.next().ok_or(USAGE)?.clone()),
                    _ => return Err(USAGE.to_string()),
                }
            }
            check_sequencer(module, render, eval.as_deref())
        }
        [package, index] if package == "package" && index == "index" => {
            index_package(std::env::current_dir().map_err(|error| error.to_string())?)
        }
        [package, index, path] if package == "package" && index == "index" => {
            index_package(PathBuf::from(path))
        }
        [package, install, identity, repository]
            if package == "package" && install == "install" =>
        {
            let app_paths = sequencer::app_paths::app_paths();
            app_paths.ensure_user_tier().map_err(|error| {
                format!("failed to initialize user content directories: {error}")
            })?;
            let result = sequencer::package_install::install_git_package(
                repository,
                identity,
                &app_paths.packages_dir(),
            )?;
            let report = sequencer::package_samples::reconcile_app_package_samples(app_paths)?;
            println!("installed {} at {}", result.identity, result.path.display());
            for error in report.errors {
                eprintln!("eseq: {error}");
            }
            Ok(())
        }
        [package, import, path] if package == "package" && import == "import" => {
            let app_paths = sequencer::app_paths::app_paths();
            app_paths.ensure_user_tier().map_err(|error| {
                format!("failed to initialize user content directories: {error}")
            })?;
            let staged = sequencer::package_install::stage_package_from_path(
                std::path::Path::new(path),
                &app_paths.packages_dir(),
            )?;
            let replace = staged.replaces_installed();
            let summary = staged.summary.clone();
            let result = sequencer::package_install::publish_staged_package(staged, replace)?;
            let report = sequencer::package_samples::reconcile_app_package_samples(app_paths)?;
            println!(
                "{} {} {} at {} ({})",
                if replace { "replaced" } else { "installed" },
                summary.identity,
                summary.version,
                result.path.display(),
                summary.describe_contents()
            );
            for error in report.errors {
                eprintln!("eseq: {error}");
            }
            Ok(())
        }
        [package, export, identity, version, out_dir, items @ ..]
            if package == "package" && export == "export" =>
        {
            use sequencer::package_export::{export_package, ExportKind, ExportRequest};
            let mut picked = Vec::new();
            for item in items {
                let (kind, name) = item.split_once(':').ok_or_else(|| {
                    format!("item `{item}` must be instrument:<name> or effect:<name>")
                })?;
                let kind = ExportKind::parse(kind)
                    .ok_or_else(|| format!("unknown item kind `{kind}`"))?;
                picked.push((kind, name.to_string()));
            }
            let request = ExportRequest {
                identity: identity.clone(),
                version: version.clone(),
                items: picked,
            };
            let report = export_package(
                sequencer::app_paths::app_paths(),
                &request,
                std::path::Path::new(out_dir),
                true,
            )?;
            println!(
                "exported {} ({} instrument(s), {} effect(s), {} preset bank(s))",
                report.archive.as_deref().unwrap_or(&report.package_dir).display(),
                report.instruments,
                report.effects,
                report.presets
            );
            for warning in report.warnings {
                eprintln!("eseq: warning: {warning}");
            }
            Ok(())
        }
        [library, rest @ ..] if library == "library" => run_library(rest),
        [samples, sync, db_path @ ..] if samples == "samples" && sync == "sync" && db_path.len() <= 1 => {
            sync_sample_db(db_path.first().map(PathBuf::from))
        }
        [samples, import, rest @ ..] if samples == "samples" && import == "import" && !rest.is_empty() => {
            import_samples(rest)
        }
        [samples, songs, query @ ..] if samples == "samples" && songs == "songs" && query.len() <= 1 => {
            list_songs(query.first().map(String::as_str))
        }
        [samples, title_cmd, hash, title] if samples == "samples" && title_cmd == "title" => {
            set_sample_title(hash, title)
        }
        [stems, serve, rest @ ..] if stems == "stems" && serve == "serve" => {
            sequencer::stem_jobs::server::run_cli(rest.iter().cloned(), sequencer::stem_jobs::library_root)
        }
        [server, rest @ ..] if server == sequencer::stem_jobs::server::SUBCOMMAND => {
            sequencer::stem_jobs::server::run_cli(rest.iter().cloned(), sequencer::stem_jobs::library_root)
        }
        [stems, status] if stems == "stems" && status == "status" => stem_status(),
        [stems, verb] if stems == "stems" && (verb == "pause" || verb == "resume") => {
            let root = sequencer::stem_jobs::library_root();
            sequencer::stem_jobs::server::set_paused(&root, verb == "pause")?;
            println!("stem jobs {}", if verb == "pause" { "paused" } else { "resumed" });
            Ok(())
        }
        [samples, delete, hashes @ ..] if samples == "samples" && delete == "delete" && !hashes.is_empty() => {
            delete_samples(hashes)
        }
        _ => Err(USAGE.to_string()),
    }
}

fn is_noui_flag(flag: &str) -> bool {
    flag == "-noui" || flag == "--noui"
}

/// Replace this process with the sibling `metal_seq`, optionally using the
/// bare Lisp root with FILE open. Exec preserves terminal output and Ctrl-C.
fn run_app(noui: bool, file: Option<&String>) -> Result<(), String> {
    use std::os::unix::process::CommandExt;

    // Resolve symlinks first: macOS reports the invoked path, so an `eseq`
    // symlinked onto PATH would otherwise look for metal_seq beside the link.
    let metal_seq = std::env::current_exe()
        .and_then(std::fs::canonicalize)
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("metal_seq")))
        .filter(|path| path.exists())
        .ok_or("metal_seq not found next to eseq")?;
    let mut command = std::process::Command::new(&metal_seq);
    if noui {
        let cwd = std::env::current_dir()
            .map_err(|error| format!("failed to read the current directory: {error}"))?;
        command.arg("noui").args(file).arg("--cwd").arg(&cwd);
    }
    let error = command.exec();
    Err(format!("cannot run {}: {error}", metal_seq.display()))
}

fn print_paths() -> Result<(), String> {
    let paths = sequencer::app_paths::app_paths();
    paths
        .ensure_user_tier()
        .map_err(|error| format!("failed to initialize user content directories: {error}"))?;
    println!("{:<20}{}", "user-root", paths.user_data_root().display());
    println!("{:<20}{}", "user-instruments", paths.user_instruments_dir().display());
    println!("{:<20}{}", "user-effects", paths.user_effects_dir().display());
    println!("{:<20}{}", "factory-instruments", paths.instruments_dir().display());
    println!("{:<20}{}", "factory-effects", paths.effects_dir().display());
    println!("{:<20}{}", "packages", paths.packages_dir().display());
    println!("{:<20}{}", "local-packages", paths.local_modules_dir().display());
    println!("{:<20}{}", "authoring", paths.authoring_dir().display());
    println!("{:<20}{}", "dgenlisp", paths.dgenlisp_tool().display());
    Ok(())
}

struct CheckSources {
    label: String,
    dsp_path: PathBuf,
    ui_path: PathBuf,
    /// The id the host loads this by (`user:bass/`, `Synths/Heat`), when the
    /// sources live in a library root; the panel render needs it.
    library_id: Option<String>,
}

/// A directory holding `dsp.lisp` (and usually `ui.lisp`), a path to that
/// `dsp.lisp`, or a library name such as `Synths/Heat` or `user:bass`.
fn resolve_check_target(kind: ArtifactKind, target: &str) -> Result<CheckSources, String> {
    let path = Path::new(target);
    let dir = if path.is_dir() {
        Some(path.to_path_buf())
    } else if path.is_file() && path.file_name().is_some_and(|name| name == "dsp.lisp") {
        path.parent().map(Path::to_path_buf)
    } else {
        None
    };
    if let Some(dir) = dir {
        let dir = std::fs::canonicalize(&dir)
            .map_err(|error| format!("cannot resolve {}: {error}", dir.display()))?;
        return Ok(CheckSources {
            label: dir.display().to_string(),
            dsp_path: dir.join("dsp.lisp"),
            ui_path: dir.join("ui.lisp"),
            library_id: library_id_for_dir(kind, &dir),
        });
    }
    let (dsp_path, ui_path) = match kind {
        ArtifactKind::Instrument => (
            sequencer::lisp_host::instrument_source_path(target)
                .map_err(|error| format!("instrument `{target}` not found: {error}"))?,
            sequencer::lisp_host::instrument_ui_path(target)
                .map_err(|error| format!("instrument `{target}` panel not found: {error}"))?,
        ),
        ArtifactKind::Effect => (
            sequencer::lisp_host::effect_source_path(target),
            sequencer::lisp_host::effect_ui_path(target),
        ),
    };
    Ok(CheckSources {
        label: target.to_string(),
        dsp_path,
        ui_path,
        library_id: Some(target.to_string()),
    })
}

fn library_id_for_dir(kind: ArtifactKind, dir: &Path) -> Option<String> {
    let paths = sequencer::app_paths::app_paths();
    let roots = match kind {
        ArtifactKind::Instrument => paths.instrument_roots(),
        ArtifactKind::Effect => paths.effect_roots(),
    };
    roots.into_iter().find_map(|root| {
        let root_path = std::fs::canonicalize(&root.path).ok()?;
        let logical = dir.strip_prefix(&root_path).ok()?.to_str()?;
        if logical.is_empty() {
            return None;
        }
        // Effect lookup takes a bare folder name for the factory and user
        // tiers; only a package effect is tier-qualified.
        Some(match (kind, &root.tier) {
            (ArtifactKind::Effect, ContentTier::Factory | ContentTier::User) => format!("{logical}/"),
            _ => format!("{}/", root.tier.qualify(logical)),
        })
    })
}

fn check_artifact(kind: ArtifactKind, target: &str, render: bool) -> Result<(), String> {
    let sources = resolve_check_target(kind, target)?;
    let dsp_source = std::fs::read_to_string(&sources.dsp_path)
        .map_err(|error| format!("cannot read {}: {error}", sources.dsp_path.display()))?;
    let ui_source = match std::fs::read_to_string(&sources.ui_path) {
        Ok(source) => Some(source),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            return Err(format!("cannot read {}: {error}", sources.ui_path.display()))
        }
    };
    let asset_base = sources.dsp_path.parent();
    let report = verify_sources(
        kind,
        VerifyMode::Library,
        &dsp_source,
        ui_source.as_deref(),
        CHECK_SAMPLE_RATE,
        asset_base,
    )
    .map_err(|failure| format!("FAIL {} ({})\n{failure}", sources.label, failure.stage.label()))?;
    let manifest = &report.compile.manifest;
    println!(
        "ok    compile   {} param(s), {} input(s), {} output(s)",
        // `__mod__…` cells are host modulation plumbing, not the author's params.
        manifest.params.iter().filter(|param| !param.name.starts_with("__")).count(),
        manifest.n_inputs,
        manifest.n_outputs
    );
    if report.ui_checked {
        println!("ok    ui.lisp   structure and param names");
    } else {
        println!("--    ui.lisp   none; the host generates a default panel");
    }
    println!("ok    {}", report.feedback);
    for warning in &report.warnings {
        println!("warn  {}", warning.replace('\n', "\n      "));
    }
    if matches!(kind, ArtifactKind::Instrument) {
        check_instrument_tags(&sources.dsp_path, &sources.label)?;
    }
    if render {
        render_panel(kind, &sources)?;
    }
    println!("PASS {}", sources.label);
    Ok(())
}

/// Tags in `instrument.json` and the sibling preset bank must come from the
/// shared vocabulary (docs/instrument-tags-spec.md); gaps only warn.
fn check_instrument_tags(dsp_path: &Path, label: &str) -> Result<(), String> {
    use sequencer::instrument_tags as tags;
    let folder = dsp_path.parent().unwrap_or(Path::new("."));
    let folder_style = dsp_path.file_name().is_some_and(|name| name == "dsp.lisp");
    let (metadata, bank) = if folder_style {
        (folder.join("instrument.json"), folder.with_extension("presets"))
    } else {
        (dsp_path.with_extension("instrument.json"), dsp_path.with_extension("presets"))
    };
    let info = sequencer::lisp_host::read_instrument_tag_info(&metadata)
        .map_err(|error| format!("FAIL {label} (tags)\n{error}"))?;
    let presets: Vec<(String, Vec<String>)> = match std::fs::read_to_string(&bank) {
        Ok(text) => {
            let value: serde_json::Value = serde_json::from_str(&text)
                .map_err(|error| format!("FAIL {label} (tags)\n{}: {error}", bank.display()))?;
            value
                .get("presets")
                .and_then(|presets| presets.as_array())
                .into_iter()
                .flatten()
                .map(|preset| {
                    let name = preset.get("name").and_then(|v| v.as_str()).unwrap_or("?").to_string();
                    let list = preset
                        .get("tags")
                        .and_then(|v| v.as_array())
                        .into_iter()
                        .flatten()
                        .filter_map(|tag| tag.as_str().map(str::to_string))
                        .collect();
                    (name, list)
                })
                .collect()
        }
        Err(_) => Vec::new(),
    };
    let report = tags::check_instrument_tags(&info.tags, info.description.as_deref(), &presets);
    if !report.errors.is_empty() {
        return Err(format!(
            "FAIL {label} (tags)\n{}\nVocabulary:\n{}",
            report.errors.join("\n"),
            tags::vocabulary::describe()
        ));
    }
    let tagged = presets.iter().filter(|(_, list)| !list.is_empty()).count();
    println!(
        "ok    tags      {} instrument tag(s), {tagged}/{} preset(s) tagged",
        info.tags.len(),
        presets.len()
    );
    for warning in &report.warnings {
        println!("warn  {warning}");
    }
    Ok(())
}

/// `eseq instruments find [--all T]… [--any T]… [--exclude T]… [--text W] [--limit N] [--json]`
fn find_sounds(flags: &[String]) -> Result<(), String> {
    use sequencer::instrument_tags as tags;
    let mut query = tags::TagQuery::default();
    let mut limit = 40usize;
    let mut as_json = false;
    let mut rest = flags.iter();
    let split = |value: &String| -> Vec<String> {
        value.split(',').map(str::trim).filter(|tag| !tag.is_empty()).map(str::to_string).collect()
    };
    while let Some(flag) = rest.next() {
        match flag.as_str() {
            "--all" | "--tag" => query.all.extend(split(rest.next().ok_or(USAGE)?)),
            "--any" => query.any.extend(split(rest.next().ok_or(USAGE)?)),
            "--exclude" => query.exclude.extend(split(rest.next().ok_or(USAGE)?)),
            "--text" => query.text = rest.next().ok_or(USAGE)?.clone(),
            "--limit" => {
                limit = rest.next().ok_or(USAGE)?.parse().map_err(|_| "--limit takes a number".to_string())?
            }
            "--json" => as_json = true,
            _ => return Err(USAGE.to_string()),
        }
    }
    let query = query.normalized();
    let hits = tags::find(&tags::catalog(), &query);
    if as_json {
        let shown: Vec<_> = hits.iter().take(limit).collect();
        println!("{}", serde_json::to_string_pretty(&shown).map_err(|error| error.to_string())?);
    } else {
        print!("{}", tags::format_hits(&hits, limit));
    }
    Ok(())
}

/// `eseq instruments tags`: the vocabulary and how many sounds carry each tag.
fn list_sound_tags() -> Result<(), String> {
    use sequencer::instrument_tags as tags;
    print!("{}", tags::vocabulary::describe());
    println!("\ncounts (presets, plus preset-less instruments):");
    for (tag, count) in tags::tag_counts(&tags::catalog()) {
        if !tag.starts_with("folder:") {
            println!("  {count:>5}  {tag}");
        }
    }
    Ok(())
}

/// Draw the panel with the app's own renderer (`metal_seq capture`, next to
/// this binary) so helper modules, layout and runtime errors are exactly what
/// the app would hit. Prints the PNG path for the author to look at.
fn render_panel(kind: ArtifactKind, sources: &CheckSources) -> Result<(), String> {
    // eseqlisp strings have no escapes, so an id with a quote can't be named.
    let Some(library_id) = sources.library_id.as_ref().filter(|id| !id.contains('"')) else {
        println!(
            "--    panel     not rendered: only content inside an instrument or effect folder \
             of the library can be loaded (see `eseq paths`)"
        );
        return Ok(());
    };
    let metal_seq = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("metal_seq")))
        .filter(|path| path.exists());
    let Some(metal_seq) = metal_seq else {
        println!("--    panel     not rendered: metal_seq not found next to eseq");
        return Ok(());
    };

    let work_dir = std::env::temp_dir().join("eseq-check");
    std::fs::create_dir_all(&work_dir)
        .map_err(|error| format!("cannot create {}: {error}", work_dir.display()))?;
    let stem: String = library_id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' })
        .collect();
    let script_path = work_dir.join(format!("{stem}.lisp"));
    let png_path = work_dir.join(format!("{stem}.png"));
    let id = format!("\"{library_id}\"");
    let (script, width) = match kind {
        ArtifactKind::Instrument => (format!("(capture-project (track :instrument {id}))\n"), 1800),
        // The effect panel sits to the right of the track's sampler panel.
        ArtifactKind::Effect => (
            format!("(capture-project (track :sampler :audio-fx ({id})))\n"),
            2600,
        ),
    };
    std::fs::write(&script_path, script)
        .map_err(|error| format!("cannot write {}: {error}", script_path.display()))?;
    let output = std::process::Command::new(&metal_seq)
        .arg("capture")
        .arg("--script")
        .arg(&script_path)
        .args(["--buffer", "fx", "--track", "0", "--hide-status"])
        .args(["--width", &width.to_string(), "--height", "520"])
        .arg("--out")
        .arg(&png_path)
        .output()
        .map_err(|error| format!("cannot run {}: {error}", metal_seq.display()))?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    let ui_path = sources.ui_path.display().to_string();
    let mut own = Vec::new();
    let mut environment = Vec::new();
    for line in stderr.lines() {
        // Module-export warnings come from eseq's own UI modules, not the
        // panel under test.
        if line.contains("is not exported by") {
            continue;
        }
        if line.contains(&ui_path) || line.contains("[lisp-error]") {
            own.push(line);
        } else if line.contains(" load error: ") {
            environment.push(line);
        }
    }
    if !own.is_empty() || (!output.status.success() && environment.is_empty()) {
        let detail = if own.is_empty() {
            stderr.lines().rev().take(5).collect::<Vec<_>>().join("\n")
        } else {
            own.join("\n")
        };
        return Err(format!("FAIL {} (panel render)\n{detail}", sources.label));
    }
    if !environment.is_empty() {
        return Err(format!(
            "FAIL {} (panel render: eseq's own UI failed to load; not caused by these files)\n{}\n\
             The instrument itself passed every other stage. Report this to the user; \
             `--no-render` skips the panel render.",
            sources.label,
            environment.join("\n")
        ));
    }
    println!("ok    panel     {}", png_path.display());
    Ok(())
}

/// `eseq sequencer check MODULE`: find the module on the load path, check
/// its header and `def-kind`s, then load it in the app's own runtime
/// (`metal_seq capture`), create an instance of each kind and draw its tab.
/// The tick is not run; the report says so.
fn check_sequencer(module: &str, render: bool, eval: Option<&str>) -> Result<(), String> {
    if !eseqlisp::modules::is_valid_module_name(module) || module.contains('"') {
        return Err(format!("`{module}` is not a module name (dotted, like `my.pulse`)"));
    }
    let paths = sequencer::app_paths::app_paths();
    let (roots, _) = paths.module_load_roots();
    let path = resolve_module_file(&roots, module).ok_or_else(|| {
        let searched: Vec<String> = roots.iter().map(|root| root.path.display().to_string()).collect();
        format!(
            "FAIL {module} (module)\nno file for `{module}`; a Local module `a.b` is \
             `a/b.lisp` under {}. Searched:\n  {}",
            paths.local_modules_dir().display(),
            searched.join("\n  ")
        )
    })?;
    let source = std::fs::read_to_string(&path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    match declared_module(&source) {
        Some(name) if name == module => {}
        Some(name) => {
            return Err(format!(
                "FAIL {module} (module)\n{} declares (module {name}); it must declare (module {module})",
                path.display()
            ))
        }
        None => {
            return Err(format!(
                "FAIL {module} (module)\n{} must begin with (module {module})",
                path.display()
            ))
        }
    }
    println!("ok    module    {}", path.display());
    let checked = check_brackets_with_imports(&roots, paths, module, &path, &source)?;
    println!("ok    parse     {checked} file(s), brackets balanced");
    let kinds = def_kind_names(&source);
    if kinds.is_empty() {
        return Err(format!(
            "FAIL {module} (def-kind)\nno (def-kind NAME …) in {}; the check needs the module \
             that declares the kind (usually the one with the panel)",
            path.display()
        ));
    }
    println!("ok    def-kind  {}", kinds.join(", "));
    if render {
        let package = sequencer::lisp_host::package_name_for_module(module);
        for kind in &kinds {
            let id = sequencer::lisp_host::kind_id(package.as_deref(), Some(module), kind);
            render_instance(module, &path, kind, &id, eval)?;
        }
    }
    println!("--    tick      not run by the check: press Play in eseq and listen");
    println!("PASS {module}");
    Ok(())
}

/// Bracket-check the module and every Local or installed module it imports,
/// transitively (factory modules are eseq's own and skipped). Returns how
/// many files were checked.
fn check_brackets_with_imports(
    roots: &[eseqlisp::ModuleLoadRoot],
    paths: &sequencer::app_paths::AppPaths,
    module: &str,
    path: &Path,
    source: &str,
) -> Result<usize, String> {
    let user_roots = user_module_roots(paths);
    let mut pending = vec![(module.to_string(), path.to_path_buf(), source.to_string())];
    let mut seen = vec![module.to_string()];
    let mut checked = 0;
    while let Some((name, file, text)) = pending.pop() {
        if let Some(problem) = bracket_problem(&text) {
            return Err(format!("FAIL {module} (parse)\n{}:{problem}", file.display()));
        }
        checked += 1;
        for import in imported_modules(&text) {
            if seen.contains(&import) {
                continue;
            }
            seen.push(import.clone());
            let Some(import_file) = resolve_module_file(roots, &import) else { continue };
            if !user_roots.iter().any(|root| import_file.starts_with(root)) {
                continue;
            }
            let import_text = std::fs::read_to_string(&import_file)
                .map_err(|error| format!("cannot read {}: {error}", import_file.display()))?;
            pending.push((import, import_file, import_text));
        }
        let _ = name;
    }
    Ok(checked)
}

/// Module names in `(import NAME …)` forms.
fn imported_modules(source: &str) -> Vec<String> {
    let code = code_only(source);
    let mut names = Vec::new();
    let mut rest = code.as_str();
    while let Some(at) = rest.find("(import") {
        rest = &rest[at + "(import".len()..];
        if !rest.starts_with(char::is_whitespace) {
            continue;
        }
        let name: String = rest
            .trim_start()
            .chars()
            .take_while(|ch| !ch.is_whitespace() && *ch != ')' && *ch != '(')
            .collect();
        if eseqlisp::modules::is_valid_module_name(&name) && !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

/// The name in a leading `(module NAME)` form, if the file starts with one.
fn declared_module(source: &str) -> Option<String> {
    let code = code_only(source);
    let rest = code.trim_start().strip_prefix('(')?.trim_start().strip_prefix("module")?;
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let name: String = rest
        .trim_start()
        .chars()
        .take_while(|ch| !ch.is_whitespace() && *ch != ')')
        .collect();
    (!name.is_empty()).then_some(name)
}

/// Every `(def-kind NAME` in the source, in order, except singletons
/// (`:key`): they have no instances or tab to check.
fn def_kind_names(source: &str) -> Vec<String> {
    let code = code_only(source);
    let mut names = Vec::new();
    let mut rest = code.as_str();
    while let Some(at) = rest.find("(def-kind") {
        rest = &rest[at + "(def-kind".len()..];
        if !rest.starts_with(char::is_whitespace) {
            continue;
        }
        let name: String = rest
            .trim_start()
            .chars()
            .take_while(|ch| !ch.is_whitespace() && *ch != ')' && *ch != '(')
            .collect();
        if !name.is_empty() && !names.contains(&name) && !form_has_key_slot(rest) {
            names.push(name);
        }
    }
    names
}

/// Whether the form whose body starts at `rest` (just after its head) has a
/// top-level `:key` slot.
fn form_has_key_slot(rest: &str) -> bool {
    let mut depth = 0usize;
    for (at, ch) in rest.char_indices() {
        match ch {
            '(' | '[' => depth += 1,
            ')' | ']' if depth == 0 => return false,
            ')' | ']' => depth -= 1,
            ':' if depth == 0 => {
                let slot: String = rest[at + 1..]
                    .chars()
                    .take_while(|ch| !ch.is_whitespace() && *ch != '(' && *ch != ')')
                    .collect();
                if slot == "key" {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

/// Load the module in the app's own runtime, create instance 1 of the kind
/// and draw its tab. `eval` runs after the project syncs, with the instance
/// reachable as `(instance-ref 1)`: fill its document with an example, or pin
/// a preview playhead.
fn render_instance(
    module: &str,
    path: &Path,
    kind: &str,
    kind_id: &str,
    eval: Option<&str>,
) -> Result<(), String> {
    let metal_seq = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("metal_seq")))
        .filter(|path| path.exists());
    let Some(metal_seq) = metal_seq else {
        println!("--    panel     not rendered: metal_seq not found next to eseq");
        return Ok(());
    };
    let work_dir = std::env::temp_dir().join("eseq-check");
    std::fs::create_dir_all(&work_dir)
        .map_err(|error| format!("cannot create {}: {error}", work_dir.display()))?;
    let stem: String = format!("{module}-{kind}")
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' })
        .collect();
    let script_path = work_dir.join(format!("{stem}.lisp"));
    let png_path = work_dir.join(format!("{stem}.png"));
    let mut script = String::from(sequencer::authoring_kit::SEQUENCER_CHECK_PROJECT);
    script.push_str(&format!("(import {module})\n"));
    script.push_str(&format!("(host-command \"instance-create\" (dict :kind \"{kind_id}\"))\n"));
    if let Some(form) = eval {
        script.push_str(&format!("(def capture-after-sync () {form})\n"));
    }
    std::fs::write(&script_path, script)
        .map_err(|error| format!("cannot write {}: {error}", script_path.display()))?;
    let buffer = format!("*{kind} · {kind} 1*");
    let output = std::process::Command::new(&metal_seq)
        .arg("capture")
        .arg("--script")
        .arg(&script_path)
        .args(["--buffer", &buffer, "--hide-status"])
        .args(["--width", "1800", "--height", "900"])
        .arg("--out")
        .arg(&png_path)
        .output()
        .map_err(|error| format!("cannot run {}: {error}", metal_seq.display()))?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    let file = path.display().to_string();
    let own: Vec<&str> = stderr
        .lines()
        .filter(|line| !line.contains("is not exported by"))
        .filter(|line| {
            line.contains(&file)
                || line.contains("[lisp-error]")
                || line.contains(module)
                || line.contains("capture-after-sync failed")
        })
        .collect();
    if !own.is_empty() || !output.status.success() {
        let mut detail = if own.is_empty() {
            stderr.lines().rev().take(5).collect::<Vec<_>>().join("\n")
        } else {
            own.join("\n")
        };
        if stderr.contains("does not exist") {
            detail.push_str(&format!(
                "\nthe `{kind}` tab did not open: the module failed to load, `def-kind {kind}` \
                 has no :view, or creating the instance failed"
            ));
        }
        return Err(format!("FAIL {module} (panel render, kind {kind})\n{detail}"));
    }
    println!("ok    panel     {kind}: {}", png_path.display());
    Ok(())
}

/// `eseq library …`: list, write and read `.eseqlib` library files
/// (docs/library-move-spec.md).
fn run_library(args: &[String]) -> Result<(), String> {
    use sequencer::library_move::{
        export_archive, human_bytes, import_archive, inventory, ExportOptions, ImportOptions, LibraryLayout, Manifest,
    };
    let app_paths = sequencer::app_paths::app_paths();
    let layout = LibraryLayout::from_app_paths(app_paths);
    let (command, rest) = args.split_first().ok_or(USAGE)?;
    let mut projects = false;
    let mut dry_run = false;
    let mut missing_from = None;
    let mut positional = Vec::new();
    let mut flags = rest.iter();
    while let Some(arg) = flags.next() {
        match arg.as_str() {
            "--projects" => projects = true,
            "--dry-run" => dry_run = true,
            "--missing-from" => missing_from = Some(PathBuf::from(flags.next().ok_or(USAGE)?)),
            flag if flag.starts_with("--") => return Err(USAGE.to_string()),
            _ => positional.push(PathBuf::from(arg)),
        }
    }
    match (command.as_str(), positional.as_slice()) {
        ("inventory", [] | [_]) => {
            let manifest = inventory(&layout, projects)?;
            let json = serde_json::to_string(&manifest).map_err(|error| error.to_string())?;
            match positional.first() {
                Some(out) => {
                    std::fs::write(out, json).map_err(|error| format!("{}: {error}", out.display()))?;
                    eprintln!(
                        "listed {} files ({}) in {}",
                        manifest.entries.len(),
                        human_bytes(manifest.total_bytes()),
                        out.display()
                    );
                }
                None => println!("{json}"),
            }
            Ok(())
        }
        ("export", [out]) => {
            let missing_from = match missing_from {
                Some(path) => {
                    let text = std::fs::read_to_string(&path).map_err(|error| format!("{}: {error}", path.display()))?;
                    Some(serde_json::from_str::<Manifest>(&text).map_err(|error| format!("{}: {error}", path.display()))?)
                }
                None => None,
            };
            let report = export_archive(&layout, out, &ExportOptions { projects, missing_from, ..ExportOptions::default() })?;
            println!(
                "wrote {} ({} files, {} instruments and effects, {}){}",
                report.path.display(),
                report.entries,
                report.units,
                human_bytes(report.bytes),
                if report.already_there > 0 {
                    format!("; left out {} files the other library already has", report.already_there)
                } else {
                    String::new()
                }
            );
            for warning in report.warnings {
                eprintln!("eseq: warning: {warning}");
            }
            Ok(())
        }
        ("import", [file]) => {
            app_paths.ensure_user_tier().map_err(|error| format!("failed to initialize user content directories: {error}"))?;
            let report = import_archive(&layout, file, &ImportOptions { dry_run, ..ImportOptions::default() })?;
            let verb = if report.dry_run { "would add" } else { "added" };
            if report.added.is_empty() {
                println!("nothing new to add ({} files already here)", report.already_here);
            } else {
                let parts: Vec<String> = report.added.iter().map(|(section, count)| format!("{count} {section}")).collect();
                println!("{verb} {} ({}); {} files already here", parts.join(", "), human_bytes(report.bytes_added), report.already_here);
            }
            for item in &report.replaced {
                println!("{} {item} from the other computer (newer); this computer's version is kept", if report.dry_run { "would use" } else { "using" });
            }
            for item in &report.kept_here {
                println!("keeping {item} from this computer (newer); the other computer's version is kept too");
            }
            if let Some(previous) = &report.previous_versions {
                println!("previous versions {} {}", if report.dry_run { "would go in" } else { "are in" }, previous.display());
            }
            let curation = &report.curation;
            if curation.changed() {
                println!(
                    "curation: {} samples, {} tags, {} favorites, {} titles, {} other facts, {} new packs, {} packs extended",
                    curation.samples_added,
                    curation.tags_added,
                    curation.favorites_added,
                    curation.titles_added,
                    curation.other_facts,
                    curation.packs_added,
                    curation.packs_extended
                );
            }
            if curation.kept_removed > 0 {
                println!("{} samples removed on this computer stay removed", curation.kept_removed);
            }
            if curation.unreadable_lines > 0 {
                eprintln!("eseq: warning: skipped {} unreadable lines of the other journal", curation.unreadable_lines);
            }
            if !report.dry_run && (curation.changed() || report.added.contains_key("samples")) {
                sync_sample_db(None)?;
            }
            Ok(())
        }
        _ => Err(USAGE.to_string()),
    }
}

fn sync_sample_db(db_path: Option<PathBuf>) -> Result<(), String> {
    let db_path = db_path.unwrap_or_else(|| sequencer::app_paths::app_paths().sample_db_path());
    let db = sequencer::sample_db::SampleDb::open(&db_path)
        .map_err(|error| format!("failed to sync {}: {error}", db_path.display()))?;
    let samples: i64 = db
        .connection()
        .query_row("SELECT COUNT(*) FROM samples", [], |row| row.get(0))
        .map_err(|error| format!("failed to count samples: {error}"))?;
    let sources: i64 = db
        .connection()
        .query_row("SELECT COUNT(*) FROM sources", [], |row| row.get(0))
        .map_err(|error| format!("failed to count sources: {error}"))?;
    let packs = db
        .packs()
        .map_err(|error| format!("failed to list packs: {error}"))?
        .len();
    println!(
        "synced {} ({samples} samples, {sources} sources, {packs} packs)",
        db_path.display()
    );
    Ok(())
}

/// Import audio into the app's sample library the way the drag-and-drop
/// modal commits it (stage, then `import_staged_samples`), titled
/// "Artist - Title" and tagged with artist and album from the file's own
/// tags when it has them. `--stems` then queues a stem job per file
/// ("Split stems & analyse") with the stem server, starting it when none is
/// running, and (unless `--no-wait`) waits for those jobs, printing
/// progress. The server keeps running either way.
fn import_samples(args: &[String]) -> Result<(), String> {
    let mut stems = false;
    let mut wait = true;
    let mut recipe: Option<String> = None;
    let mut batch_tags = Vec::new();
    let mut files = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--stems" => stems = true,
            "--no-wait" => wait = false,
            "--recipe" => recipe = Some(args.next().ok_or("--recipe needs a value")?.clone()),
            "--tag" => batch_tags.push(args.next().ok_or("--tag needs a value")?.clone()),
            flag if flag.starts_with("--") => return Err(format!("unknown flag {flag}\n{USAGE}")),
            path => files.push(PathBuf::from(path)),
        }
    }
    if files.is_empty() {
        return Err(USAGE.to_string());
    }
    let paths = sequencer::app_paths::app_paths();
    let db_path = paths.sample_db_path();
    let mut db = sequencer::sample_db::SampleDb::open(&db_path)
        .map_err(|error| format!("failed to open {}: {error}", db_path.display()))?;
    let mut staged = sequencer::sample_import::stage_paths(&files, &db);
    // (artist, album, folder) per file, for the album's record and cover.
    let mut albums: Vec<(PathBuf, AlbumKey, Option<(String, Vec<u8>)>)> = Vec::new();
    for sample in &mut staged {
        let mut meta = audio_file_tags(&sample.source_path);
        if meta.title.is_none() {
            let art = meta.art.take();
            meta = folder_tags(&sample.source_path);
            meta.art = art;
        }
        if let Some(folder) = sample.source_path.parent() {
            let fallback = folder_tags(&sample.source_path);
            let key = AlbumKey {
                artist: meta.artist.clone().or(fallback.artist),
                album: meta.album.clone().or(fallback.album).or_else(|| {
                    folder.file_name().and_then(|name| name.to_str()).map(str::to_string)
                }),
                folder: folder.to_path_buf(),
            };
            albums.push((sample.source_path.clone(), key, meta.art.take()));
        }
        if let Some(title) = &meta.title {
            sample.title = match &meta.artist {
                Some(artist) => format!("{artist} - {title}"),
                None => title.clone(),
            };
        }
        sample.tags.extend(meta.artist.iter().chain(meta.album.iter()).cloned());
        sample.tags = sequencer::sample_import::normalize_tags(&sample.tags);
    }
    let summary =
        sequencer::sample_import::import_staged_samples(&staged, &batch_tags, &paths.samples_dir(), &mut db);
    println!(
        "imported {} sample(s) into {}, skipped {} duplicate(s), {} failed",
        summary.imported,
        db_path.display(),
        summary.duplicates,
        summary.failed
    );
    let candidates: Vec<(String, String)> = staged
        .iter()
        .filter(|sample| db.contains_sample(sample.hash.as_deref().unwrap_or("")).unwrap_or(false))
        .filter_map(|sample| Some((sample.hash.clone()?, sample.title.clone())))
        .collect();
    let in_library: Vec<(PathBuf, String)> = staged
        .iter()
        .filter(|sample| db.contains_sample(sample.hash.as_deref().unwrap_or("")).unwrap_or(false))
        .filter_map(|sample| Some((sample.source_path.clone(), sample.hash.clone()?)))
        .collect();
    let covered = link_album_sources(&mut db, &paths.samples_dir(), albums, &in_library)?;
    if covered.0 > 0 {
        println!("linked {} album(s) as sources, {} with cover art", covered.0, covered.1);
    }
    drop(db);
    if !stems {
        return Ok(());
    }
    let host = sequencer::stem_jobs::host();
    for (hash, title) in &candidates {
        let queued = host.enqueue(hash, Some(title), recipe.as_deref(), false)?;
        println!("{} {title} ({hash})", if queued { "queued" } else { "already queued or done:" });
    }
    host.resume();
    if !wait {
        let root = sequencer::stem_jobs::library_root();
        match sequencer::stem_jobs::server::running_pid(&root) {
            Some(pid) => println!("the stem server (pid {pid}) is working through the queue"),
            None => println!("the stem server is starting; see eseq stems status"),
        }
        return Ok(());
    }
    let wanted: std::collections::HashSet<&str> = candidates.iter().map(|(hash, _)| hash.as_str()).collect();
    let pending = |host: &sequencer::stem_jobs::StemJobHost| {
        host.jobs().iter().any(|job| {
            wanted.contains(job.request.song.as_str())
                && matches!(
                    job.state.status,
                    sequencer::stem_jobs::JobStatus::Queued | sequencer::stem_jobs::JobStatus::Running
                )
        })
    };
    let started = std::time::Instant::now();
    let mut last = String::new();
    while pending(host) {
        std::thread::sleep(std::time::Duration::from_secs(2));
        let line = host
            .jobs()
            .iter()
            .find(|job| job.state.status == sequencer::stem_jobs::JobStatus::Running)
            .map(|job| {
                format!(
                    "{} - {} {:.0}%",
                    job.request.title.as_deref().unwrap_or(&job.request.song),
                    job.state.stage,
                    job.state.progress * 100.0
                )
            })
            .unwrap_or_default();
        if line != last && !line.is_empty() {
            println!("[{:>5}s] {line}", started.elapsed().as_secs());
            last = line;
        }
    }
    let mut failed = 0;
    for job in host.jobs().iter().filter(|job| wanted.contains(job.request.song.as_str())) {
        let title = job.request.title.as_deref().unwrap_or(&job.request.song);
        match &job.state.error {
            Some(error) => {
                failed += 1;
                println!("{} {title}: {error}", job.state.status.name());
            }
            None => println!("{} {title}", job.state.status.name()),
        }
    }
    println!("stem jobs finished in {}s", started.elapsed().as_secs());
    if failed > 0 {
        return Err(format!("{failed} stem job(s) failed"));
    }
    Ok(())
}

/// Delete songs, with any stems made from them, from the library and the
/// store, the way the browser's delete does (journaled).
fn delete_samples(hashes: &[String]) -> Result<(), String> {
    let db_path = sequencer::app_paths::app_paths().sample_db_path();
    let mut db = sequencer::sample_db::SampleDb::open(&db_path)
        .map_err(|error| format!("failed to open {}: {error}", db_path.display()))?;
    let mut removed = 0;
    for hash in hashes {
        removed += db.delete_song_and_stems(hash).map_err(|error| format!("failed to delete {hash}: {error}"))?.len();
    }
    println!("deleted {removed} sample(s)");
    Ok(())
}

/// The stem server and its queue.
fn stem_status() -> Result<(), String> {
    use sequencer::stem_jobs::JobStatus;
    let root = sequencer::stem_jobs::library_root();
    match sequencer::stem_jobs::server::running_pid(&root) {
        Some(pid) => println!("stem server: running (pid {pid})"),
        None => println!("stem server: not running (start it with eseq stems serve)"),
    }
    if sequencer::stem_jobs::server::is_paused(&root) {
        println!("paused (eseq stems resume to continue)");
    }
    let host = sequencer::stem_jobs::StemJobHost::open_client(&root, None);
    let jobs = host.jobs();
    for job in jobs.iter().filter(|job| matches!(job.state.status, JobStatus::Running | JobStatus::Failed)) {
        let title = job.request.title.as_deref().unwrap_or(&job.request.song);
        match job.state.status {
            JobStatus::Running => {
                println!("running  {title} - {} {:.0}%", job.state.stage, job.state.progress * 100.0)
            }
            _ => println!("failed   {title}: {}", job.state.error.as_deref().unwrap_or("")),
        }
    }
    let count = |status| jobs.iter().filter(|job| job.state.status == status).count();
    println!(
        "{} queued, {} running, {} done, {} failed",
        count(JobStatus::Queued),
        count(JobStatus::Running),
        count(JobStatus::Done),
        count(JobStatus::Failed)
    );
    Ok(())
}

/// The library's songs with stems, as Spores and the browser list them.
fn list_songs(query: Option<&str>) -> Result<(), String> {
    let db_path = sequencer::app_paths::app_paths().sample_db_path();
    let db = sequencer::sample_db::SampleDb::open(&db_path)
        .map_err(|error| format!("failed to open {}: {error}", db_path.display()))?;
    let songs = db.songs_with_stems(query).map_err(|error| format!("failed to list songs: {error}"))?;
    for song in &songs {
        let segments = db.song_analysis(&song.hash, None)?.map_or(0, |doc| doc.segments.len());
        println!(
            "{}  {}  bpm {}  key {}  {} segment(s)  stems [{}]",
            song.hash,
            song.title.as_deref().unwrap_or("(untitled)"),
            song.bpm.map_or("-".to_string(), |bpm| format!("{bpm:.1}")),
            song.key.as_deref().unwrap_or("-"),
            segments,
            song.roles.join(" ")
        );
    }
    println!("{} song(s) with stems", songs.len());
    Ok(())
}

/// Rename a library sample the way the browser's rename does (a user title).
fn set_sample_title(hash: &str, title: &str) -> Result<(), String> {
    let db_path = sequencer::app_paths::app_paths().sample_db_path();
    let db = sequencer::sample_db::SampleDb::open(&db_path)
        .map_err(|error| format!("failed to open {}: {error}", db_path.display()))?;
    if !db.contains_sample(hash).map_err(|error| error.to_string())? {
        return Err(format!("no sample {hash} in {}", db_path.display()));
    }
    db.set_title(hash, Some(title)).map_err(|error| format!("failed to set the title: {error}"))?;
    println!("{hash}: {title}");
    Ok(())
}

/// For an untagged file in an "Artist - Album" folder: the file name less
/// its track number as the title, artist and album from the folder.
fn folder_tags(path: &Path) -> AudioFileTags {
    let mut out = AudioFileTags::default();
    let folder = path.parent().and_then(|dir| dir.file_name()).and_then(|name| name.to_str());
    let Some((artist, album)) = folder.and_then(|folder| folder.split_once(" - ")) else {
        return out;
    };
    let stem = sequencer::sample_import::default_title_for_path(path);
    let title = stem.trim_start_matches(|ch: char| ch.is_ascii_digit() || matches!(ch, ' ' | '.' | '-'));
    if !title.is_empty() {
        out.title = Some(title.to_string());
    }
    out.artist = Some(artist.trim().to_string());
    out.album = Some(album.trim().to_string());
    out
}

struct AlbumKey {
    artist: Option<String>,
    album: Option<String>,
    folder: PathBuf,
}

/// Link each imported song to a `record` source for its album, with the
/// album's cover as the source's front image; stems inherit it through
/// their derivation. The record's wire id comes from artist and album, so
/// importing an album again finds the same record. The cover is an image in
/// the album's folder (`cover`, `folder`, `front`, …), else the art embedded
/// in one of its files. Returns (albums linked, albums with a cover).
fn link_album_sources(
    db: &mut sequencer::sample_db::SampleDb,
    samples_dir: &Path,
    albums: Vec<(PathBuf, AlbumKey, Option<(String, Vec<u8>)>)>,
    in_library: &[(PathBuf, String)],
) -> Result<(usize, usize), String> {
    use sha2::{Digest, Sha256};
    use std::collections::BTreeMap;
    let hash_of = |path: &Path| in_library.iter().find(|(file, _)| file == path).map(|(_, hash)| hash.clone());
    // (artist, album) -> (folder, hashes, embedded art)
    let mut groups: BTreeMap<(String, String), (PathBuf, Vec<String>, Option<(String, Vec<u8>)>)> = BTreeMap::new();
    for (path, key, art) in albums {
        let (Some(album), Some(hash)) = (key.album.clone(), hash_of(&path)) else { continue };
        let artist = key.artist.clone().unwrap_or_default();
        let entry = groups.entry((artist, album)).or_insert_with(|| (key.folder.clone(), Vec::new(), None));
        entry.1.push(hash);
        if entry.2.is_none() {
            entry.2 = art;
        }
    }
    let assets_dir = samples_dir
        .parent()
        .map(|root| root.join(sequencer::sample_db::ASSETS_DIR))
        .ok_or("the sample store has no parent folder")?;
    let mut covers = 0;
    let linked = groups.len();
    for ((artist, album), (folder, hashes, embedded)) in groups {
        let cover = folder_cover(&folder)
            .and_then(|path| {
                let ext = path.extension()?.to_str()?.to_ascii_lowercase();
                Some((ext, std::fs::read(&path).ok()?))
            })
            .or_else(|| {
                embedded.map(|(mime, bytes)| (if mime.contains("png") { "png" } else { "jpg" }.to_string(), bytes))
            });
        let image = match cover {
            Some((ext, bytes)) => {
                let ext = if ext == "jpeg" { "jpg".to_string() } else { ext };
                let hash: String = Sha256::digest(&bytes).iter().map(|byte| format!("{byte:02x}")).collect();
                let target = assets_dir.join(format!("{hash}.{ext}"));
                if !target.is_file() {
                    std::fs::create_dir_all(&assets_dir).map_err(|error| error.to_string())?;
                    std::fs::write(&target, &bytes).map_err(|error| format!("{}: {error}", target.display()))?;
                }
                covers += 1;
                Some(sequencer::sample_db::SourceImage { role: "front".into(), hash, ext: Some(ext), mime_type: None })
            }
            None => None,
        };
        let digest = Sha256::digest(format!("album\0{}\0{}", artist.to_lowercase(), album.to_lowercase()).as_bytes());
        let id = format!("user:{}", digest.iter().take(16).map(|byte| format!("{byte:02x}")).collect::<String>());
        let mut fields = serde_json::Map::new();
        if !artist.is_empty() {
            fields.insert("creator".into(), serde_json::Value::String(artist.clone()));
        }
        fields.insert("title".into(), serde_json::Value::String(album.clone()));
        let uid = db
            .put_source(sequencer::sample_db::SourceFact {
                id,
                layer: Some("file".into()),
                source_kind: Some("record".into()),
                fields,
                assets: image.into_iter().collect(),
                ..Default::default()
            })
            .map_err(|error| format!("failed to record {album}: {error}"))?;
        let refs: Vec<&str> = hashes.iter().map(String::as_str).collect();
        db.set_sample_source(&refs, Some("record"), Some(&uid))
            .map_err(|error| format!("failed to link {album}'s songs: {error}"))?;
    }
    Ok((linked, covers))
}

/// An album folder's cover image: a conventionally named one, else the
/// largest image in the folder.
fn folder_cover(folder: &Path) -> Option<PathBuf> {
    let images: Vec<PathBuf> = std::fs::read_dir(folder)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "jpg" | "jpeg" | "png"))
        })
        .collect();
    let named = |names: &[&str]| {
        images.iter().find(|path| {
            path.file_stem()
                .and_then(|stem| stem.to_str())
                .is_some_and(|stem| names.iter().any(|name| stem.to_ascii_lowercase().starts_with(name)))
        })
    };
    named(&["cover", "folder", "front", "album"])
        .cloned()
        .or_else(|| images.iter().max_by_key(|path| path.metadata().map(|meta| meta.len()).unwrap_or(0)).cloned())
}

#[derive(Default)]
struct AudioFileTags {
    title: Option<String>,
    artist: Option<String>,
    album: Option<String>,
    /// Embedded front cover (or the first picture): media type and bytes.
    art: Option<(String, Vec<u8>)>,
}

/// Title, artist and album from a file's own tags (ID3, Vorbis comments,
/// RIFF INFO), as far as symphonia reads them.
fn audio_file_tags(path: &Path) -> AudioFileTags {
    use symphonia::core::meta::{MetadataOptions, StandardTagKey};
    let mut out = AudioFileTags::default();
    let Ok(file) = std::fs::File::open(path) else {
        return out;
    };
    let stream = symphonia::core::io::MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = symphonia::core::probe::Hint::new();
    if let Some(ext) = path.extension().and_then(|ext| ext.to_str()) {
        hint.with_extension(ext);
    }
    let Ok(mut probed) = symphonia::default::get_probe().format(
        &hint,
        stream,
        &Default::default(),
        &MetadataOptions::default(),
    ) else {
        return out;
    };
    let mut tags = Vec::new();
    let mut visuals = Vec::new();
    if let Some(revision) = probed.metadata.get().as_ref().and_then(|metadata| metadata.current()) {
        tags.extend(revision.tags().iter().cloned());
        visuals.extend(revision.visuals().iter().cloned());
    }
    if let Some(revision) = probed.format.metadata().current() {
        tags.extend(revision.tags().iter().cloned());
        visuals.extend(revision.visuals().iter().cloned());
    }
    let front = visuals
        .iter()
        .find(|visual| visual.usage == Some(symphonia::core::meta::StandardVisualKey::FrontCover))
        .or_else(|| visuals.first());
    out.art = front.filter(|visual| !visual.data.is_empty()).map(|visual| (visual.media_type.clone(), visual.data.to_vec()));
    for tag in tags {
        let value = tag.value.to_string().trim().to_string();
        if value.is_empty() {
            continue;
        }
        let slot = match tag.std_key {
            Some(StandardTagKey::TrackTitle) => &mut out.title,
            Some(StandardTagKey::Artist) => &mut out.artist,
            Some(StandardTagKey::Album) => &mut out.album,
            _ => continue,
        };
        slot.get_or_insert(value);
    }
    out
}

fn index_package(path: PathBuf) -> Result<(), String> {
    let lines = sequencer::sample_manifest::index_package(&path)?;
    let count = lines
        .iter()
        .filter(|line| {
            matches!(
                line,
                sequencer::sample_manifest::SampleManifestLine::Sample(_)
            )
        })
        .count();
    println!(
        "indexed {count} sample(s) into {}",
        path.join("samples.jsonl").display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{bracket_problem, declared_module, def_kind_names, imported_modules};

    #[test]
    fn sequencer_check_reads_the_module_header_and_kind_names() {
        let source = ";; (def-kind commented-out)\n(module my.pulse)\n(import my.pulse-core)\n\
                      (def x \"(def-kind in-a-string\")\n(def-kind pulse\n  :view p)\n\
                      (def-kind other :view q) ; (def-kind trailing)\n(def-kinds nope)\n\
                      (def-kind menu :key () :state ((open false)))\n";
        assert_eq!(declared_module(source).as_deref(), Some("my.pulse"));
        assert_eq!(def_kind_names(source), vec!["pulse".to_string(), "other".to_string()]);
        assert_eq!(declared_module("(def x 1)\n(module late)"), None);
        assert_eq!(declared_module("(modules x)"), None);
        assert_eq!(imported_modules(source), vec!["my.pulse-core".to_string()]);
    }

    #[test]
    fn sequencer_check_points_at_the_unbalanced_bracket() {
        assert_eq!(bracket_problem("(a (b \")\") ; )\n c)"), None);
        assert_eq!(
            bracket_problem("(def a 1)\n(def b (+ 1\n  2)\n(def c 3)").as_deref(),
            Some("2: this `(` is never closed")
        );
        assert_eq!(bracket_problem("(a))").as_deref(), Some("1: `)` has nothing to close"));
        assert_eq!(
            bracket_problem("(each xs |i|\n  [a)").as_deref(),
            Some("2: `)` closes the `[` opened on line 2")
        );
    }

    #[test]
    fn sequencer_check_tracks_strings_across_lines() {
        assert_eq!(bracket_problem("(def doc \"first\nhas (paren; and ) \")\n(def b 1)"), None);
        assert_eq!(
            def_kind_names("(module m)\n(def d \"x\n(def-kind fake\")\n(def-kind real :view v)"),
            vec!["real".to_string()]
        );
        assert_eq!(
            bracket_problem("(def doc \"a\nb\")\n(def c (+ 1\n 2)").as_deref(),
            Some("3: this `(` is never closed")
        );
    }
}
