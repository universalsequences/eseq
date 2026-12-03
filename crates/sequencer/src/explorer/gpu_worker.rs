//! Persistent Metal GPU batch forward renderer and batched Metal GPU autograd
//! refiner client talking to `DGenLisp explorer-gpu-render` / `explorer-gpu-refine`.
//!
//! Architecture:
//! - Forward batching keeps one `DGenLisp explorer-gpu-render` child process
//!   alive per `(patch_hash, lanes, frames, gate, pitch_hz)` so the Metal
//!   pipelines are compiled ONCE (~1.2s) and every subsequent batch dispatches
//!   directly on GPU (~1,500–3,700 hits/s on Apple Silicon).
//! - Autograd refinement runs in its own short-lived `DGenLisp explorer-gpu-refine`
//!   process so `realize()` and `backward()` never share a process, respecting
//!   DGenLazy's strict process-isolation invariant.
//! - If a synth uses DSP ops that Metal lane-lifting does not support yet, the
//!   client fails cleanly without crashing and callers transparently fall back
//!   to the bit-exact 10-core CPU `.dylib` pool.

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct GpuRenderKey {
    pub patch_hash: u64,
    pub lanes: usize,
    pub frames: usize,
    pub gate_frames: usize,
    pub pitch_centi_hz: i64,
    pub sample_rate: u32,
}

pub struct ExplorerGpuRenderSession {
    pub key: GpuRenderKey,
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    work_dir: PathBuf,
    batch_seq: u64,
    pub compile_ms: f64,
}

impl ExplorerGpuRenderSession {
    pub fn spawn(
        dgen_tool: &Path,
        effective_source: &str,
        asset_base: Option<&Path>,
        sample_rate: u32,
        lanes: usize,
        frames: usize,
        gate_frames: usize,
        pitch_hz: f32,
        key: GpuRenderKey,
    ) -> Result<Self, String> {
        let work_dir = std::env::temp_dir().join(format!(
            "eseq_explorer_gpu_{}_{}_{}",
            std::process::id(),
            key.patch_hash,
            lanes
        ));
        fs::create_dir_all(&work_dir)
            .map_err(|e| format!("failed creating explorer GPU dir: {e}"))?;
        let patch_path = work_dir.join("patch.lisp");
        fs::write(&patch_path, effective_source)
            .map_err(|e| format!("failed writing explorer GPU patch: {e}"))?;

        let mut cmd = Command::new(dgen_tool);
        cmd.arg("explorer-gpu-render")
            .arg("--patch")
            .arg(&patch_path)
            .arg("--sample-rate")
            .arg(sample_rate.to_string())
            .arg("--lanes")
            .arg(lanes.to_string())
            .arg("--frames")
            .arg(frames.to_string())
            .arg("--gate-frames")
            .arg(gate_frames.to_string())
            .arg("--pitch-hz")
            .arg(format!("{pitch_hz:.4}"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        if let Some(base) = asset_base {
            cmd.arg("--asset-base").arg(base);
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("failed spawning DGenLisp explorer-gpu-render: {e}"))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "explorer-gpu-render missing stdin".to_string())?;
        let stdout_pipe = child
            .stdout
            .take()
            .ok_or_else(|| "explorer-gpu-render missing stdout".to_string())?;
        let mut stdout = BufReader::new(stdout_pipe);

        let mut ready_line = String::new();
        let n = stdout
            .read_line(&mut ready_line)
            .map_err(|e| format!("failed reading GPU worker ready line: {e}"))?;
        if n == 0 {
            let _ = child.kill();
            let _ = child.wait();
            return Err("DGenLisp explorer-gpu-render exited without ready banner".to_string());
        }
        let parsed: serde_json::Value = serde_json::from_str(ready_line.trim())
            .map_err(|e| format!("invalid GPU worker ready JSON: {e} ({ready_line})"))?;
        if !parsed.get("ok").and_then(|v| v.as_bool()).unwrap_or(false) {
            let err = parsed
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown GPU init error")
                .to_string();
            let _ = child.kill();
            let _ = child.wait();
            return Err(err);
        }
        let compile_ms = parsed
            .get("compile_ms")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0);

        Ok(Self {
            key,
            child,
            stdin,
            stdout,
            work_dir,
            batch_seq: 0,
            compile_ms,
        })
    }

    /// Render `candidates` on the compiled Metal GPU runner, returning a flat
    /// row-major `[candidates.len() × frames]` f32 buffer plus GPU render time.
    pub fn render_batch(
        &mut self,
        candidates: &[BTreeMap<String, f32>],
    ) -> Result<(Vec<f32>, f64), String> {
        if candidates.is_empty() {
            return Ok((Vec::new(), 0.0));
        }
        self.batch_seq = self.batch_seq.wrapping_add(1);
        let out_bin = self.work_dir.join(format!("batch_{}.f32", self.batch_seq & 3));
        let req = serde_json::json!({
            "op": "render",
            "out_bin": out_bin.to_string_lossy(),
            "candidates": candidates,
        });
        let line = serde_json::to_string(&req)
            .map_err(|e| format!("failed serializing GPU render request: {e}"))?;
        self.stdin
            .write_all(line.as_bytes())
            .and_then(|_| self.stdin.write_all(b"\n"))
            .and_then(|_| self.stdin.flush())
            .map_err(|e| format!("failed writing to GPU render worker: {e}"))?;

        let mut resp_line = String::new();
        let n = self
            .stdout
            .read_line(&mut resp_line)
            .map_err(|e| format!("failed reading GPU render response: {e}"))?;
        if n == 0 {
            return Err("GPU render worker terminated unexpectedly".to_string());
        }
        let resp: serde_json::Value = serde_json::from_str(resp_line.trim())
            .map_err(|e| format!("invalid GPU render response JSON: {e}"))?;
        if !resp.get("ok").and_then(|v| v.as_bool()).unwrap_or(false) {
            let err = resp
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("GPU render failed")
                .to_string();
            return Err(err);
        }
        let gpu_ms = resp.get("gpu_ms").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let bytes = fs::read(&out_bin)
            .map_err(|e| format!("failed reading GPU output binary {}: {e}", out_bin.display()))?;
        let expected_floats = candidates.len() * self.key.frames;
        let expected_bytes = expected_floats * std::mem::size_of::<f32>();
        if bytes.len() < expected_bytes {
            return Err(format!(
                "short GPU output binary: got {} bytes, expected {}",
                bytes.len(),
                expected_bytes
            ));
        }
        let mut floats = Vec::with_capacity(expected_floats);
        for chunk in bytes[..expected_bytes].chunks_exact(4) {
            floats.push(f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
        }
        Ok((floats, gpu_ms))
    }
}

impl Drop for ExplorerGpuRenderSession {
    fn drop(&mut self) {
        let _ = self.stdin.write_all(b"{\"op\":\"quit\"}\n");
        let _ = self.stdin.flush();
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_dir_all(&self.work_dir);
    }
}

#[derive(Clone, Debug)]
pub struct GpuRefineOutcome {
    pub candidates: Vec<BTreeMap<String, f32>>,
    pub steps: usize,
    pub learnable_count: usize,
    pub init_loss: f32,
    pub final_loss: f32,
    pub gpu_ms: f64,
}

/// Run batched Metal GPU Adam autograd refinement across `candidates` in parallel
/// via `DGenLisp explorer-gpu-refine`, honouring `cancel` cleanly.
pub fn run_gpu_autograd_refine(
    dgen_tool: &Path,
    effective_source: &str,
    asset_base: Option<&Path>,
    target_wav: &Path,
    candidates: &[BTreeMap<String, f32>],
    learnable_filter: Option<&[String]>,
    sample_rate: u32,
    frames: usize,
    gate_frames: usize,
    pitch_hz: f32,
    steps: usize,
    lr: f32,
    cancel: &Arc<AtomicBool>,
) -> Result<GpuRefineOutcome, String> {
    if candidates.is_empty() {
        return Err("no candidates supplied to GPU autograd refine".to_string());
    }
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let work_dir =
        std::env::temp_dir().join(format!("eseq_explorer_refine_{}_{}", std::process::id(), stamp));
    fs::create_dir_all(&work_dir)
        .map_err(|e| format!("failed creating GPU refine work dir: {e}"))?;

    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(work_dir.clone());

    let patch_path = work_dir.join("patch.lisp");
    let cands_path = work_dir.join("candidates.json");
    let out_path = work_dir.join("refined.json");
    fs::write(&patch_path, effective_source)
        .map_err(|e| format!("failed writing refine patch: {e}"))?;
    let cands_json = serde_json::to_string(candidates)
        .map_err(|e| format!("failed serializing refine candidates: {e}"))?;
    fs::write(&cands_path, cands_json)
        .map_err(|e| format!("failed writing refine candidates: {e}"))?;

    let mut cmd = Command::new(dgen_tool);
    cmd.arg("explorer-gpu-refine")
        .arg("--patch")
        .arg(&patch_path)
        .arg("--target")
        .arg(target_wav)
        .arg("--candidates")
        .arg(&cands_path)
        .arg("--out")
        .arg(&out_path)
        .arg("--sample-rate")
        .arg(sample_rate.to_string())
        .arg("--frames")
        .arg(frames.to_string())
        .arg("--gate-frames")
        .arg(gate_frames.to_string())
        .arg("--pitch-hz")
        .arg(format!("{pitch_hz:.4}"))
        .arg("--steps")
        .arg(steps.clamp(1, 200).to_string())
        .arg("--lr")
        .arg(format!("{lr:.5}"))
        .arg("--max-seconds")
        .arg("22")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if let Some(base) = asset_base {
        cmd.arg("--asset-base").arg(base);
    }
    if let Some(names) = learnable_filter {
        if !names.is_empty() {
            cmd.arg("--learnable").arg(names.join(","));
        }
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed spawning DGenLisp explorer-gpu-refine: {e}"))?;

    let deadline = Instant::now() + Duration::from_secs(55);
    loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            return Err("cancelled".to_string());
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err("GPU autograd refine timed out".to_string());
        }
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("GPU refine wait error: {e}"));
            }
        }
    }

    if !out_path.exists() {
        let mut msg = String::new();
        if let Some(mut out) = child.stdout.take() {
            let _ = std::io::Read::read_to_string(&mut out, &mut msg);
        }
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(msg.trim()) {
            if let Some(err) = v.get("error").and_then(|e| e.as_str()) {
                return Err(err.to_string());
            }
        }
        return Err(format!("GPU autograd refine produced no output ({msg})"));
    }

    let raw = fs::read_to_string(&out_path)
        .map_err(|e| format!("failed reading GPU refine output: {e}"))?;
    let val: serde_json::Value = serde_json::from_str(&raw)
        .map_err(|e| format!("invalid GPU refine output JSON: {e}"))?;
    if !val.get("ok").and_then(|v| v.as_bool()).unwrap_or(false) {
        let err = val
            .get("error")
            .and_then(|v| v.as_str())
            .unwrap_or("GPU autograd refine failed")
            .to_string();
        return Err(err);
    }

    let mut out_cands = Vec::new();
    if let Some(arr) = val.get("candidates").and_then(|v| v.as_array()) {
        for item in arr {
            let mut map = BTreeMap::new();
            if let Some(obj) = item.as_object() {
                for (k, v) in obj {
                    if let Some(f) = v.as_f64() {
                        if f.is_finite() {
                            map.insert(k.clone(), f as f32);
                        }
                    }
                }
            }
            out_cands.push(map);
        }
    }
    if out_cands.len() != candidates.len() {
        return Err("GPU refine returned mismatched candidate count".to_string());
    }

    Ok(GpuRefineOutcome {
        candidates: out_cands,
        steps: val.get("steps").and_then(|v| v.as_u64()).unwrap_or(0) as usize,
        learnable_count: val
            .get("learnable_count")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as usize,
        init_loss: val.get("init_loss").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32,
        final_loss: val.get("final_loss").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32,
        gpu_ms: val.get("gpu_ms").and_then(|v| v.as_f64()).unwrap_or(0.0),
    })
}

pub fn hash_source_str(s: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}
