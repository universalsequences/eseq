//! What the dynamics effects did during an offline render: how much a
//! Compressor reduced, and how much each band of an OTT cut or lifted. The
//! effects already keep these meters in their node state for the UI; a
//! render reads them after every block and keeps the statistics, so they can
//! be read back once it is done.

use std::sync::atomic::Ordering;

use serde_json::{json, Value};

use crate::app::App;
use crate::audiograph::{self, LiveGraph};
use crate::effects::{compressor, ott};

/// Gain under this much, in dB, is the effect at rest.
const ACTIVE_DB: f32 = 0.5;
const OTT_BANDS: [&str; 3] = ["low", "mid", "high"];

enum Meter {
    /// Gain reduction, dB (zero or negative), one reading per meter stride.
    Compressor { last_write: Option<f32>, reduction: Vec<f32> },
    /// Each band's applied gain, dB (negative cuts, positive lifts), one
    /// reading per rendered block.
    Ott { gain: [Vec<f32>; 3] },
}

/// One watched dynamics effect.
pub(super) struct DynamicsWatch {
    kind: &'static str,
    index: usize,
    slot: usize,
    name: String,
    node_id: i32,
    state: Vec<f32>,
    meter: Meter,
}

fn meter_for(name: &str) -> Option<(Meter, usize)> {
    match name {
        "Compressor" => Some((Meter::Compressor { last_write: None, reduction: Vec::new() }, compressor::COMPRESSOR_STATE_SIZE)),
        "OTT" => Some((Meter::Ott { gain: Default::default() }, ott::OTT_STATE_SIZE)),
        _ => None,
    }
}

/// Watch every Compressor and OTT on a track or bus of `app`.
pub(super) fn install(app: &App, lg: *mut LiveGraph) -> Vec<DynamicsWatch> {
    let mut found = Vec::new();
    for (track, chain) in app.state.pattern.effect_chains.iter().enumerate().take(app.tracks.len()) {
        let Some(descriptors) = app.graph.effect_descriptors.get(track) else { continue };
        for (slot, state) in chain.iter().enumerate() {
            let node_id = state.node_id.load(Ordering::Relaxed) as i32;
            if let Some(descriptor) = descriptors.get(slot).filter(|_| node_id > 0) {
                found.push(("track", track, slot, descriptor.name.clone(), node_id));
            }
        }
    }
    for (bus, state) in app.buses.iter().enumerate() {
        for (slot, effect) in state.effect_slots.iter().enumerate() {
            if let Some(descriptor) = state.effect_descriptors.get(slot).filter(|_| effect.node_id != 0) {
                found.push(("bus", bus, slot, descriptor.name.clone(), effect.node_id as i32));
            }
        }
    }
    found
        .into_iter()
        .filter_map(|(kind, index, slot, name, node_id)| {
            let (meter, floats) = meter_for(&name)?;
            unsafe { audiograph::add_node_to_watchlist(lg, node_id) }
                .then(|| DynamicsWatch { kind, index, slot, name, node_id, state: vec![0.0; floats], meter })
        })
        .collect()
}

impl DynamicsWatch {
    /// Read the node's meters; call after each rendered block.
    pub(super) fn sample(&mut self, lg: *mut LiveGraph) {
        let bytes = self.state.len() * std::mem::size_of::<f32>();
        let mut size = 0usize;
        let copied = unsafe { audiograph::get_node_state_into(lg, self.node_id, self.state.as_mut_ptr().cast(), bytes, &mut size) };
        if !copied || size < bytes {
            return;
        }
        match &mut self.meter {
            Meter::Compressor { last_write, reduction } => {
                let write = self.state[compressor::STATE_RING_WRITE];
                // The ring's write counter only grows, but for one wrap far
                // beyond any render; take what was written since last time.
                let fresh = last_write.map_or(write, |last| write - last).clamp(0.0, compressor::METER_RING_LEN as f32) as usize;
                for back in (1..=fresh).rev() {
                    let entry = (write as usize + compressor::METER_RING_LEN - back) % compressor::METER_RING_LEN;
                    reduction.push(self.state[compressor::STATE_METER_RING + entry * 2 + 1]);
                }
                *last_write = Some(write);
            }
            Meter::Ott { gain } => {
                for (band, readings) in gain.iter_mut().enumerate() {
                    readings.push(self.state[ott::STATE_METER_GAIN_DB + band]);
                }
            }
        }
    }

    /// What the effect did over the render, or None if it never ran.
    pub(super) fn report(&self) -> Option<Value> {
        let mut row = json!({ "kind": self.kind, "index": self.index, "slot": self.slot, "effect": self.name });
        match &self.meter {
            Meter::Compressor { reduction, .. } => {
                if reduction.is_empty() {
                    return None;
                }
                let amounts: Vec<f32> = reduction.iter().map(|gain| -gain).collect();
                row["reduction"] = gain_stats(&amounts, reduction.len());
            }
            Meter::Ott { gain } => {
                if gain[0].is_empty() {
                    return None;
                }
                row["bands"] = gain
                    .iter()
                    .zip(OTT_BANDS)
                    .map(|(readings, band)| {
                        let cuts: Vec<f32> = readings.iter().map(|gain| -gain).collect();
                        json!({ "band": band, "cut": gain_stats(&cuts, readings.len()), "lift": gain_stats(readings, readings.len()) })
                    })
                    .collect();
            }
        }
        Some(row)
    }
}

/// How much and how often `amounts` (dB, positive when working) were over
/// rest, out of `total` readings.
fn gain_stats(amounts: &[f32], total: usize) -> Value {
    let mut active: Vec<f32> = amounts.iter().copied().filter(|amount| *amount >= ACTIVE_DB).collect();
    active.sort_by(f32::total_cmp);
    let round = |value: f32| (value as f64 * 10.0).round() / 10.0;
    let at = |fraction: f64| active.get(((active.len().max(1) - 1) as f64 * fraction).round() as usize).copied().unwrap_or(0.0);
    json!({
        "active_pct": (100.0 * active.len() as f64 / total.max(1) as f64).round(),
        "typical_db": round(at(0.5)),
        "max_db": round(active.last().copied().unwrap_or(0.0)),
    })
}

pub(super) fn rows(watches: &[DynamicsWatch]) -> Vec<Value> {
    watches.iter().filter_map(DynamicsWatch::report).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stats_count_only_the_time_spent_working() {
        let stats = gain_stats(&[0.0, 0.2, 2.0, 4.0, 6.0, -3.0, 0.0, 0.0], 8);
        assert_eq!(stats["active_pct"], 38.0);
        assert_eq!(stats["typical_db"], 4.0);
        assert_eq!(stats["max_db"], 6.0);
        let idle = gain_stats(&[0.0, 0.1], 2);
        assert_eq!((idle["active_pct"].as_f64(), idle["max_db"].as_f64()), (Some(0.0), Some(0.0)));
    }

    #[test]
    fn only_the_effects_with_gain_meters_are_watched() {
        assert!(meter_for("Compressor").is_some());
        assert!(meter_for("OTT").is_some());
        assert!(meter_for("EQ8").is_none());
    }
}
