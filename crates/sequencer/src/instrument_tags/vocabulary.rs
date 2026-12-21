//! The closed tag vocabulary factory content is held to
//! (docs/instrument-tags-spec.md §3). User overlay tags are free-form.

/// One facet: its `prefix:` name, the label the browser shows over its
/// accordion, and its values in display order.
pub struct Facet {
    pub name: &'static str,
    pub label: &'static str,
    pub values: &'static [&'static str],
}

pub const ROLE: Facet = Facet {
    name: "role",
    label: "Role",
    values: &[
        "bass", "lead", "pad", "keys", "pluck", "mallet", "strings", "brass", "wind", "voice",
        "chord", "arp", "sequence", "texture", "drone", "fx", "kit", "kick", "snare", "clap",
        "hat", "cymbal", "tom", "perc",
    ],
};

pub const SYNTHESIS: Facet = Facet {
    name: "synthesis",
    label: "Synthesis",
    values: &[
        "physical-model", "modal", "waveguide", "fm", "subtractive", "virtual-analog",
        "wavetable", "additive", "phase-distortion", "granular", "sample", "neural", "noise",
        "chaotic",
    ],
};

pub const CHARACTER: Facet = Facet {
    name: "character",
    label: "Character",
    values: &[
        "bright", "dark", "warm", "airy", "glassy", "metallic", "wooden", "acoustic",
        "electronic", "gritty", "lofi", "clean", "punchy", "soft", "evolving", "static",
    ],
};

/// Faceted tags in browser order.
pub const FACETS: &[Facet] = &[ROLE, SYNTHESIS, CHARACTER];

/// Unfaceted factory tags (instrument capabilities).
pub const PLAIN: &[&str] = &["pitched", "unpitched", "mono", "poly", "generative"];

/// The facet a tag belongs to, if it has a `prefix:`.
pub fn facet_of(tag: &str) -> Option<&'static Facet> {
    let (prefix, _) = tag.split_once(':')?;
    FACETS.iter().find(|facet| facet.name == prefix)
}

/// Accepts a tag factory content may ship. `folder:` tags are derived, never
/// written.
pub fn validate_factory_tag(tag: &str) -> Result<(), String> {
    if tag != tag.trim().to_ascii_lowercase() {
        return Err("tags are lowercase with no surrounding spaces".to_string());
    }
    match tag.split_once(':') {
        None if PLAIN.contains(&tag) => Ok(()),
        None => Err(format!("unknown tag; plain tags are {}", PLAIN.join(", "))),
        Some(("folder", _)) => Err("folder: tags come from the folder; do not write them".to_string()),
        Some((prefix, value)) => match FACETS.iter().find(|facet| facet.name == prefix) {
            Some(facet) if facet.values.contains(&value) => Ok(()),
            Some(facet) => Err(format!(
                "unknown {} value; one of {}",
                facet.name,
                facet.values.join(", ")
            )),
            None => Err(format!(
                "unknown facet '{prefix}'; facets are {}",
                FACETS.iter().map(|facet| facet.name).collect::<Vec<_>>().join(", ")
            )),
        },
    }
}

/// Tags `tag` implies at query time (§3.5).
pub fn implied_tags(tag: &str) -> &'static [&'static str] {
    match tag {
        "role:kick" | "role:snare" | "role:clap" | "role:hat" | "role:cymbal" | "role:tom" => {
            &["role:perc"]
        }
        "synthesis:modal" | "synthesis:waveguide" => &["synthesis:physical-model"],
        _ => &[],
    }
}

/// The whole vocabulary as text, for agent prompts and `eseq instruments tags`.
pub fn describe() -> String {
    let mut out = String::new();
    for facet in FACETS {
        out.push_str(&format!(
            "{}: {}\n",
            facet.name,
            facet.values.iter().map(|v| format!("{}:{v}", facet.name)).collect::<Vec<_>>().join(" ")
        ));
    }
    out.push_str(&format!("plain: {}\n", PLAIN.join(" ")));
    out.push_str(
        "implied: role:{kick,snare,clap,hat,cymbal,tom} -> role:perc; \
         synthesis:{modal,waveguide} -> synthesis:physical-model\n",
    );
    out.push_str("folder:<slug> tags come from the instrument's folder.\n");
    out
}
