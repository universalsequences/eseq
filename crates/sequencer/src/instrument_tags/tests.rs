use super::*;

fn tags(list: &[&str]) -> Vec<String> {
    list.iter().map(|tag| tag.to_string()).collect()
}

#[test]
fn folder_tags_slug_every_folder_but_the_instrument() {
    assert_eq!(folder_tags("Physical Models/PM Flute/"), tags(&["folder:physical-models"]));
    assert_eq!(folder_tags("Drums/Kits/808 Kick"), tags(&["folder:drums", "folder:kits"]));
    assert!(folder_tags("Solo/").is_empty());
}

#[test]
fn vocabulary_accepts_known_and_rejects_unknown() {
    assert!(validate_factory_tag("role:perc").is_ok());
    assert!(validate_factory_tag("synthesis:physical-model").is_ok());
    assert!(validate_factory_tag("pitched").is_ok());
    assert!(validate_factory_tag("role:percussion").is_err());
    assert!(validate_factory_tag("vibe:chill").is_err());
    assert!(validate_factory_tag("folder:drums").is_err());
    assert!(validate_factory_tag("Role:perc").is_err());
}

#[test]
fn implications_let_perc_find_drum_roles_and_modal_find_physical_models() {
    let expanded = expand(&tags(&["synthesis:modal", "role:snare"]));
    assert!(matches(
        &expanded,
        &tags(&["synthesis:physical-model", "role:perc"]),
        &[],
        &[]
    ));
    assert!(!matches(&expanded, &tags(&["role:perc"]), &[], &tags(&["role:snare"])));
    assert!(matches(&expanded, &[], &tags(&["role:bass", "role:snare"]), &[]));
}

#[test]
fn overlay_add_and_remove_round_trip_against_shipped_tags() {
    let shipped = tags(&["role:bass", "character:dark"]);
    let mut store = TagOverlayStore::default();
    store.remove("k", "character:dark", &shipped);
    store.add("k", "Wobbly ", &shipped);
    assert_eq!(store.apply("k", shipped.clone()), tags(&["role:bass", "wobbly"]));
    // Re-adding a shipped tag just undoes its removal; removing a user tag
    // drops it; an empty entry is pruned.
    store.add("k", "character:dark", &shipped);
    store.remove("k", "wobbly", &shipped);
    assert_eq!(store.apply("k", shipped.clone()), shipped);
    assert!(store.get("k").is_none());
}

fn catalog_fixture() -> Vec<TaggedInstrument> {
    let store = TagOverlayStore::default();
    let mk = |id: &str, logical: &str, own: &[&str], presets: &[(&str, &[&str])]| {
        let own = tags(own);
        let effective = instrument_effective_tags(&store, id, logical, &own);
        TaggedInstrument {
            id: id.to_string(),
            logical: logical.to_string(),
            load_name: logical.to_string(),
            tier: "factory".to_string(),
            description: Some(format!("{logical} description")),
            presets: presets
                .iter()
                .map(|(name, preset_tags)| TaggedPreset {
                    name: name.to_string(),
                    own_tags: tags(preset_tags),
                    tags: preset_effective_tags(&store, id, name, &effective, &tags(preset_tags)),
                })
                .collect(),
            own_tags: own,
            tags: effective,
        }
    };
    vec![
        mk(
            "factory:Drums/PM Bongos",
            "Drums/PM Bongos/",
            &["synthesis:physical-model", "unpitched", "role:perc"],
            &[("Dry", &["character:wooden"]), ("Wet", &[])],
        ),
        mk(
            "factory:Synths/Anima",
            "Synths/Anima/",
            &["synthesis:modal", "pitched"],
            &[("Concert Grand", &["role:keys"]), ("Struck Bar", &["role:mallet"])],
        ),
        mk("factory:Sequencers/Ratchet", "Sequencers/Ratchet/", &["generative"], &[]),
    ]
}

#[test]
fn find_combines_instrument_and_preset_tags_across_folders() {
    let catalog = catalog_fixture();
    let query = TagQuery { all: tags(&["synthesis:physical-model", "role:perc"]), ..Default::default() }
        .normalized();
    let hits = find(&catalog, &query);
    let names: Vec<_> = hits.iter().map(|hit| hit.preset.clone().unwrap()).collect();
    assert_eq!(names, vec!["Dry", "Wet"]);
    assert!(hits[0].tags.contains(&"folder:drums".to_string()));

    let query = TagQuery { all: tags(&["synthesis:physical-model"]), text: "grand".into(), ..Default::default() }
        .normalized();
    let hits = find(&catalog, &query);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].preset.as_deref(), Some("Concert Grand"));

    let query = TagQuery { all: tags(&["generative"]), ..Default::default() }.normalized();
    let hits = find(&catalog, &query);
    assert_eq!(hits.len(), 1);
    assert!(hits[0].preset.is_none());
}

#[test]
fn tag_counts_include_implied_tags() {
    let counts = tag_counts(&catalog_fixture());
    assert_eq!(counts.get("synthesis:physical-model"), Some(&4));
    assert_eq!(counts.get("role:perc"), Some(&2));
}

#[test]
fn check_reports_unknown_vocab_as_errors_and_gaps_as_warnings() {
    let report = check_instrument_tags(
        &tags(&["synthesis:fm", "character:bogus"]),
        Some("An FM synth."),
        &[("A".to_string(), tags(&["role:bass"])), ("B".to_string(), Vec::new())],
    );
    assert_eq!(report.errors.len(), 1);
    assert!(report.warnings.iter().any(|w| w.contains("no role:")));
    let clean = check_instrument_tags(&tags(&["synthesis:fm", "role:kick"]), Some("x"), &[(
        "A".to_string(),
        Vec::new(),
    )]);
    assert!(clean.errors.is_empty() && clean.warnings.is_empty());
}

/// Every factory instrument and preset ships only vocabulary tags.
#[test]
fn factory_content_uses_only_the_closed_vocabulary() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../content/instruments");
    let mut problems = Vec::new();
    for entry in walk(&root) {
        let text = std::fs::read_to_string(&entry).unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        let mut check = |where_: String, list: Option<&serde_json::Value>| {
            for tag in list.and_then(|v| v.as_array()).into_iter().flatten() {
                let tag = tag.as_str().unwrap_or_default();
                if let Err(error) = validate_factory_tag(tag) {
                    problems.push(format!("{where_}: '{tag}': {error}"));
                }
            }
        };
        if entry.file_name().is_some_and(|name| name == "instrument.json") {
            check(entry.display().to_string(), value.get("tags"));
        } else {
            for preset in value.get("presets").and_then(|v| v.as_array()).into_iter().flatten() {
                let name = preset.get("name").and_then(|v| v.as_str()).unwrap_or("?");
                check(format!("{} / {name}", entry.display()), preset.get("tags"));
            }
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            out.extend(walk(&path));
        } else if path.file_name().is_some_and(|name| name == "instrument.json")
            || path.extension().is_some_and(|ext| ext == "presets")
        {
            out.push(path);
        }
    }
    out
}

#[test]
fn format_hits_groups_by_instrument_and_hides_folder_tags() {
    let catalog = catalog_fixture();
    let query = TagQuery { all: tags(&["role:perc"]), ..Default::default() }.normalized();
    let text = format_hits(&find(&catalog, &query), 1);
    assert!(text.starts_with("2 match(es)."), "{text}");
    assert!(text.contains("factory:Drums/PM Bongos  (load: \"Drums/PM Bongos/\")"), "{text}");
    assert!(text.contains("\"Dry\""), "{text}");
    assert!(!text.contains("folder:"), "{text}");
    assert!(text.contains("1 more"), "{text}");
}
