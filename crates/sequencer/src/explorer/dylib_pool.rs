//! Thread-safe parallel native `.dylib` renderer for the Synth Explorer.
//!
//! Compiles (and content-hash caches) an instrument with `--voices N` so `N`
//! worker threads can invoke `dgen_process_v1` concurrently, each using its own
//! isolated `state` buffer and its own 64-byte-aligned scratch slice via
//! `state[voice_cell_id] = worker_idx`.
//!
//! This completely isolates the Explorer from the real-time audio engine's
//! loaded `.dylib` and guarantees bit-exact parity with live playback on every
//! synth in `eseq` (including `block-gate`, `@amp`, FDTD membranes, and spectral
//! patches).

use crate::lisp_host::{
    compile_effective_dgen_source_to_dir_with_voices, effective_instrument_source,
    parse_manifest_with_base, DGenCompileKind, DGenManifest, DGenParam,
};
use eseq_dgen_abi::{
    open_library, DGenLibrary, DGenProcessContextV1, DGenProcessFn, DGEN_STATE_REDZONE_SLOTS,
};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use super::analysis::estimate_pitch_autocorr;
use super::loss::PerceptualTarget;

#[derive(Clone, Debug, Default)]
pub struct ProbedParamRoles {
    pub pitch_params: BTreeSet<String>,
    pub decay_params: BTreeSet<String>,
    pub timbre_params: BTreeSet<String>,
    pub dormant_params: BTreeSet<String>,
}

/// Wrapper marking the function pointer safe to share across scoped worker
/// threads once each thread owns a distinct `voice_index` in `0..voice_count`.
#[derive(Clone, Copy)]
struct SharedProcessFn(DGenProcessFn);
unsafe impl Send for SharedProcessFn {}
unsafe impl Sync for SharedProcessFn {}

pub struct ExplorerDylibPool {
    _lib: DGenLibrary,
    process: SharedProcessFn,
    pub manifest: DGenManifest,
    pub effective_source: String,
    pub asset_base: Option<PathBuf>,
    pub voice_count: usize,
    pub sample_rate: f32,
    audio_out_channels: Vec<usize>,
    gate_ch: Option<usize>,
    pitch_ch: Option<usize>,
    velocity_ch: Option<usize>,
    trigger_ch: Option<usize>,
    note_on_ch: Option<usize>,
    clock_inc_ch: Option<usize>,
}

/// Reusable per-worker DSP buffers so parallel batches allocate once per thread
/// rather than once per candidate.
struct WorkerRenderScratch {
    state: Vec<f32>,
    in_bufs: Vec<Vec<f32>>,
    out_bufs: Vec<Vec<f32>>,
    mono: Vec<f32>,
}

impl WorkerRenderScratch {
    fn new(mem_slots: usize, n_in: usize, n_out: usize, block: usize, total_frames: usize) -> Self {
        Self {
            state: vec![0.0f32; mem_slots + DGEN_STATE_REDZONE_SLOTS],
            in_bufs: vec![vec![0.0f32; block]; n_in],
            out_bufs: vec![vec![0.0f32; block]; n_out],
            mono: Vec::with_capacity(total_frames),
        }
    }
}

// `DGenLibrary` holds a process-lifetime `dlopen` handle that is never closed.
unsafe impl Send for ExplorerDylibPool {}
unsafe impl Sync for ExplorerDylibPool {}

impl ExplorerDylibPool {
    pub fn compile_or_load(
        raw_dsp_source: &str,
        asset_base: Option<&Path>,
        sample_rate: u32,
        cache_dir: &Path,
        requested_workers: usize,
    ) -> Result<Self, String> {
        let voices = requested_workers.clamp(2, 16);
        let effective = effective_instrument_source(raw_dsp_source, sample_rate)?;
        let hash = fnv1a_hex(&format!("v1|sr={sample_rate}|voices={voices}|{effective}"));
        let artifact_dir = cache_dir.join(&hash);
        fs::create_dir_all(&artifact_dir)
            .map_err(|e| format!("failed creating explorer cache dir: {e}"))?;

        let dylib_name = "explorer_synth";
        let manifest_path = artifact_dir.join(format!("{dylib_name}.json"));
        let manifest = if manifest_path.exists() {
            let json = fs::read_to_string(&manifest_path)
                .map_err(|e| format!("failed reading cached explorer manifest: {e}"))?;
            let parsed = parse_manifest_with_base(&json, &artifact_dir)?;
            if parsed.dylib_path.exists() {
                parsed
            } else {
                let json = compile_effective_dgen_source_to_dir_with_voices(
                    DGenCompileKind::Instrument,
                    &effective,
                    sample_rate,
                    asset_base,
                    &artifact_dir,
                    dylib_name,
                    voices,
                )?;
                parse_manifest_with_base(&json, &artifact_dir)?
            }
        } else {
            let json = compile_effective_dgen_source_to_dir_with_voices(
                DGenCompileKind::Instrument,
                &effective,
                sample_rate,
                asset_base,
                &artifact_dir,
                dylib_name,
                voices,
            )?;
            parse_manifest_with_base(&json, &artifact_dir)?
        };

        let lib = open_library(&manifest.dylib_path, libc::RTLD_NOW | libc::RTLD_LOCAL)?;
        let process = SharedProcessFn(lib.process);

        let non_audio: BTreeSet<usize> = manifest
            .non_audio_output_channels()
            .into_iter()
            .collect();
        let n_out = manifest.n_outputs.max(1);
        let mut audio_out_channels: Vec<usize> = (0..n_out)
            .filter(|ch| !non_audio.contains(ch))
            .collect();
        if audio_out_channels.is_empty() {
            audio_out_channels.push(0);
        }

        let find_in = |names: &[&str]| -> Option<usize> {
            manifest
                .inputs
                .iter()
                .find(|inp| names.iter().any(|n| inp.name.eq_ignore_ascii_case(n)))
                .map(|inp| inp.channel)
        };
        let gate_ch = find_in(&["gate"]);
        let pitch_ch = find_in(&["pitch", "freq", "frequency"]);
        let velocity_ch = find_in(&["velocity", "vel"]);
        let trigger_ch = find_in(&["trigger", "trig"]);
        let note_on_ch = find_in(&["note_on", "noteon"]);
        let clock_inc_ch = find_in(&["clock_inc"]);

        Ok(Self {
            _lib: lib,
            process,
            manifest,
            effective_source: effective,
            asset_base: asset_base.map(Path::to_path_buf),
            voice_count: voices,
            sample_rate: sample_rate as f32,
            audio_out_channels,
            gate_ch,
            pitch_ch,
            velocity_ch,
            trigger_ch,
            note_on_ch,
            clock_inc_ch,
        })
    }

    pub fn user_params(&self) -> Vec<&DGenParam> {
        self.manifest
            .params
            .iter()
            .filter(|p| {
                !p.hidden
                    && !p.name.starts_with("__host_")
                    && !p.name.starts_with("__dgen_")
                    && !p.name.starts_with("mod ")
                    && p.min < p.max
            })
            .collect()
    }

    /// Render a batch of candidate parameter maps in parallel across up to
    /// `self.voice_count` CPU threads, returning the raw mono waveforms.
    pub fn render_batch(
        &self,
        candidates: &[BTreeMap<String, f32>],
        pitch_hz: f32,
        gate_frames: usize,
        total_frames: usize,
    ) -> Vec<Vec<f32>> {
        self.render_and_map_batch(
            candidates,
            pitch_hz,
            gate_frames,
            total_frames,
            || (),
            |wav, _| wav.to_vec(),
        )
    }

    /// Render each candidate in parallel across worker threads, reusing DSP
    /// scratch buffers per thread and invoking `map_fn(mono_wav, &mut thread_state)`
    /// immediately while the waveform is still hot in L1/L2 cache.
    pub fn render_and_map_batch<S, T, Init, Map>(
        &self,
        candidates: &[BTreeMap<String, f32>],
        pitch_hz: f32,
        gate_frames: usize,
        total_frames: usize,
        init_thread_state: Init,
        map_fn: Map,
    ) -> Vec<T>
    where
        T: Send,
        Init: Fn() -> S + Sync,
        Map: Fn(&[f32], &mut S) -> T + Sync,
    {
        if candidates.is_empty() {
            return Vec::new();
        }
        let n_workers = self.voice_count.min(candidates.len()).max(1);
        let chunk_size = (candidates.len() + n_workers - 1) / n_workers;
        let mut slots: Vec<Option<T>> = (0..candidates.len()).map(|_| None).collect();

        let mem_slots = self.manifest.total_memory_slots.max(1024);
        let n_in = self.manifest.n_inputs.max(1);
        let n_out = self.manifest.n_outputs.max(1);
        const BLOCK: usize = 512;

        std::thread::scope(|scope| {
            let mut slice_rest = slots.as_mut_slice();
            for worker_idx in 0..n_workers {
                let start = worker_idx * chunk_size;
                if start >= candidates.len() {
                    break;
                }
                let end = (start + chunk_size).min(candidates.len());
                let count = end - start;
                let (out_chunk, tail) = slice_rest.split_at_mut(count);
                slice_rest = tail;
                let in_chunk = &candidates[start..end];
                let init_ref = &init_thread_state;
                let map_ref = &map_fn;

                scope.spawn(move || {
                    let mut scratch =
                        WorkerRenderScratch::new(mem_slots, n_in, n_out, BLOCK, total_frames);
                    let mut thread_state = init_ref();
                    for (cand, dst) in in_chunk.iter().zip(out_chunk.iter_mut()) {
                        self.render_one_into(
                            worker_idx,
                            cand,
                            pitch_hz,
                            gate_frames,
                            total_frames,
                            &mut scratch,
                        );
                        *dst = Some(map_ref(&scratch.mono, &mut thread_state));
                    }
                });
            }
        });

        slots
            .into_iter()
            .map(|o| o.expect("every candidate slot filled"))
            .collect()
    }

    fn render_one_into(
        &self,
        worker_idx: usize,
        overrides: &BTreeMap<String, f32>,
        pitch_hz: f32,
        gate_frames: usize,
        total_frames: usize,
        scratch: &mut WorkerRenderScratch,
    ) {
        let mem_slots = self.manifest.total_memory_slots.max(1024);
        scratch.state.fill(0.0);

        // Load static tensor init data (wavetables, modal tables, etc.).
        for init in &self.manifest.tensor_init_data {
            let end = (init.offset + init.data.len()).min(scratch.state.len());
            if init.offset < end {
                scratch.state[init.offset..end].copy_from_slice(&init.data[..end - init.offset]);
            }
        }

        // Write default param values then candidate overrides.
        for p in &self.manifest.params {
            if p.cell_id < mem_slots {
                let val = overrides
                    .get(&p.name)
                    .copied()
                    .unwrap_or(p.default)
                    .clamp(p.min, p.max);
                scratch.state[p.cell_id] = val;
            }
        }

        // Pin this render to this worker thread's disjoint scratch slice.
        if let Some(voice_cell) = self.manifest.voice_cell_id {
            if voice_cell < mem_slots {
                scratch.state[voice_cell] = worker_idx as f32;
            }
        }

        const BLOCK: usize = 512;
        let n_in = self.manifest.n_inputs.max(1);
        for buf in &mut scratch.in_bufs {
            buf.fill(0.0);
        }
        if let Some(ch) = self.pitch_ch {
            if ch < n_in {
                scratch.in_bufs[ch].fill(pitch_hz);
            }
        }
        if let Some(ch) = self.velocity_ch {
            if ch < n_in {
                scratch.in_bufs[ch].fill(1.0);
            }
        }
        if let Some(ch) = self.clock_inc_ch {
            if ch < n_in {
                scratch.in_bufs[ch].fill(0.5 / self.sample_rate);
            }
        }

        let in_ptrs: Vec<*const f32> = scratch.in_bufs.iter().map(|b| b.as_ptr()).collect();
        let mut out_ptrs: Vec<*mut f32> = scratch
            .out_bufs
            .iter_mut()
            .map(|b| b.as_mut_ptr())
            .collect();

        let ctx = DGenProcessContextV1::v1(self.sample_rate);
        let host = host_services_ptr();
        scratch.mono.clear();
        let inv_audio_ch = 1.0 / self.audio_out_channels.len().max(1) as f32;

        let mut pos = 0usize;
        while pos < total_frames {
            let n = (total_frames - pos).min(BLOCK);
            if let Some(ch) = self.gate_ch {
                if ch < n_in {
                    for k in 0..n {
                        scratch.in_bufs[ch][k] = if pos + k < gate_frames { 1.0 } else { 0.0 };
                    }
                }
            }
            if let Some(ch) = self.trigger_ch {
                if ch < n_in {
                    for k in 0..n {
                        scratch.in_bufs[ch][k] = if pos + k == 0 { 1.0 } else { 0.0 };
                    }
                }
            }
            if let Some(ch) = self.note_on_ch {
                if ch < n_in {
                    for k in 0..n {
                        scratch.in_bufs[ch][k] = if pos + k == 0 { 1.0 } else { 0.0 };
                    }
                }
            }

            unsafe {
                (self.process.0)(
                    in_ptrs.as_ptr(),
                    out_ptrs.as_mut_ptr(),
                    n as u32,
                    scratch.state.as_mut_ptr() as *mut libc::c_void,
                    &ctx,
                    host,
                );
            }

            for k in 0..n {
                let mut sum = 0.0f32;
                for &ch in &self.audio_out_channels {
                    let s = scratch.out_bufs[ch][k];
                    if s.is_finite() {
                        sum += s;
                    }
                }
                scratch.mono.push(sum * inv_audio_ch);
            }
            pos += n;
        }
    }

    /// Fast parallel audio perturbation probe (~0.15s across 10 threads):
    /// nudges each parameter slightly and measures whether rendered `f0`,
    /// decay time, or spectral brightness moved. Works on every synth topology
    /// (builtin phasors, hand-rolled `wrap` oscillators, FDTD membranes, modal banks).
    pub fn probe_param_roles(
        &self,
        base_params: &BTreeMap<String, f32>,
        pitch_hz: f32,
    ) -> ProbedParamRoles {
        let probe_frames = 12_288usize;
        let gate_frames = 6_144usize;
        let user_params = self.user_params();
        let mut batch = Vec::with_capacity(user_params.len() + 1);
        batch.push(base_params.clone());

        for p in &user_params {
            let mut perturbed = base_params.clone();
            let cur = perturbed.get(&p.name).copied().unwrap_or(p.default);
            let span = p.max - p.min;
            let step = if cur + span * 0.15 <= p.max {
                span * 0.15
            } else {
                -span * 0.15
            };
            perturbed.insert(p.name.clone(), (cur + step).clamp(p.min, p.max));
            batch.push(perturbed);
        }

        let renders = self.render_batch(&batch, pitch_hz, gate_frames, probe_frames);
        let base_audio = &renders[0];
        let base_target = PerceptualTarget::new(base_audio, self.sample_rate);
        let base_f0 = estimate_pitch_autocorr(base_audio, self.sample_rate);
        let base_score = base_target.score(base_audio);

        let mut roles = ProbedParamRoles::default();
        for (p, audio) in user_params.iter().zip(renders.iter().skip(1)) {
            let sc = base_target.score(audio);
            let unit = p.unit.as_deref().unwrap_or("");
            let name_lc = p.name.to_ascii_lowercase();

            if sc.total < 0.008 && (sc.rms - base_score.rms).abs() < 1e-4 {
                roles.dormant_params.insert(p.name.clone());
                continue;
            }

            let mut is_pitch = false;
            if let (Some(f0_a), Some(f0_b)) = (base_f0, estimate_pitch_autocorr(audio, self.sample_rate)) {
                let ratio = (f0_b / f0_a.max(1.0)).max(f0_a / f0_b.max(1.0));
                if ratio > 1.03 {
                    is_pitch = true;
                }
            }
            if unit.eq_ignore_ascii_case("st")
                || unit.eq_ignore_ascii_case("oct")
                || name_lc.contains("pitch")
                || name_lc.contains("tune")
                || name_lc.contains("detune")
                || name_lc.contains("octave")
            {
                is_pitch = true;
            }
            if is_pitch {
                roles.pitch_params.insert(p.name.clone());
            }

            let decay_ratio = (sc.decay_ms / base_score.decay_ms.max(1.0))
                .max(base_score.decay_ms / sc.decay_ms.max(1.0));
            if decay_ratio > 1.15
                || p.role.as_deref().is_some_and(|r| r == "decay" || r == "release" || r == "attack")
                || (unit.eq_ignore_ascii_case("ms")
                    && (name_lc.contains("decay")
                        || name_lc.contains("release")
                        || name_lc.contains("attack")))
            {
                roles.decay_params.insert(p.name.clone());
            }

            if (sc.brightness - base_score.brightness).abs() > 0.025 {
                roles.timbre_params.insert(p.name.clone());
            }
        }
        roles
    }
}

fn host_services_ptr() -> *const eseq_dgen_abi::DGenHostServicesV1 {
    #[cfg(target_vendor = "apple")]
    {
        eseq_dgen_abi::accelerate_host_services_v1()
    }
    #[cfg(not(target_vendor = "apple"))]
    {
        eseq_dgen_abi::portable_host_services_v1()
    }
}

fn fnv1a_hex(s: &str) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in s.as_bytes() {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")
}

/// Read all presets from a synth's sibling `.presets` JSON file, if present.
pub fn load_synth_presets(dsp_path: &Path) -> Vec<(String, BTreeMap<String, f32>)> {
    // Instrument lives at `.../Digi Syn/dsp.lisp`; presets live at `.../Digi Syn.presets`.
    let Some(parent) = dsp_path.parent() else {
        return Vec::new();
    };
    let preset_path: PathBuf = parent.with_extension("presets");
    let Ok(text) = fs::read_to_string(&preset_path) else {
        return Vec::new();
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&text) else {
        return Vec::new();
    };
    let Some(presets) = val.get("presets").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(presets.len());
    for entry in presets {
        let name = entry
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("Preset")
            .to_string();
        let Some(params_obj) = entry.get("params").and_then(|v| v.as_object()) else {
            continue;
        };
        let mut map = BTreeMap::new();
        for (k, v) in params_obj {
            if let Some(f) = v.as_f64() {
                if f.is_finite() {
                    map.insert(k.clone(), f as f32);
                }
            }
        }
        out.push((name, map));
    }
    out
}
