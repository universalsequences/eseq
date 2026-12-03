//! Registry for built-in effects whose DSP implementation is compiled DGenLisp.

use crate::lisp_host::DGenSourceOrigin;

#[derive(Clone, Copy)]
pub struct DGenBuiltin {
    pub name: &'static str,
    pub source: &'static str,
    pub origin: DGenSourceOrigin,
}

pub const NAMES: &[&str] = &[
    super::conv_reverb::NAME,
    super::filter_table::NAME,
    super::es_compressor::NAME,
];

/// DGenLisp built-ins superseded by newer native built-ins: omitted from
/// user-facing pickers (`builtin_effect_names`) while remaining loadable via
/// `find` so saved projects keep rendering unchanged.
pub const RETIRED_NAMES: &[&str] = &[super::conv_reverb::NAME];

pub fn find(name: &str) -> Option<DGenBuiltin> {
    if name == super::conv_reverb::NAME {
        Some(DGenBuiltin {
            name: super::conv_reverb::NAME,
            source: super::conv_reverb::dsp_source(),
            origin: DGenSourceOrigin::BuiltinConvolutionReverb,
        })
    } else if name == super::filter_table::NAME {
        Some(DGenBuiltin {
            name: super::filter_table::NAME,
            source: super::filter_table::dsp_source(),
            origin: DGenSourceOrigin::BuiltinFilterTable,
        })
    } else if name == super::es_compressor::NAME {
        Some(DGenBuiltin {
            name: super::es_compressor::NAME,
            source: super::es_compressor::dsp_source(),
            origin: DGenSourceOrigin::BuiltinEsCompressor,
        })
    } else {
        None
    }
}

pub fn contains(name: &str) -> bool {
    find(name).is_some()
}

/// Per-node teardown for every DGen effect node, built-in or user source:
/// each chain path that deletes or replaces an effect node calls this.
pub fn clear_instance(node_id: i32) {
    crate::lisp_host::clear_effect_probes(node_id);
    super::conv_reverb::clear_instance(node_id);
    super::converb::clear_instance(node_id);
    super::filter_table::clear_instance(node_id);
    // ES Compressor keeps no per-instance state.
}
