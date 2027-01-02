//! What the agent has changed in the user's mix this conversation, net: each
//! setting once, from the value it had before the agent first touched it to
//! the value it has now. The pane draws it as a change list, so the user
//! reads what happened from the edits themselves and not from the agent's
//! account of them.
//!
//! Built from the mix tools' own results, which carry the old value (`was`).
//! A setting put back where it started (an effect bypassed for a test and
//! restored) drops out, and so does everything about an effect the agent
//! added and then removed.

use serde_json::Value;

use super::project_tools::{
    ADD_EFFECT_TOOL, COPY_TO_ALL_SCENES_TOOL, REMOVE_EFFECT_TOOL, SET_EFFECT_PARAMS_TOOL, SET_VOLUME_TOOL,
    ADD_MODULATOR_TRACK_TOOL, PATCH_CABLE_TOOL, SET_INSTRUMENT_PARAMS_TOOL, TRANSPOSE_TOOL, WRITE_PATTERN_TOOL,
};

/// The slot the list files a track's instrument under: after any effect.
const INSTRUMENT_SLOT: u64 = u64::MAX;

#[derive(Clone, Debug, PartialEq)]
pub enum ChangeKind {
    /// A setting moved from `was` to `now`.
    Set,
    /// The agent added this effect.
    Added,
    /// The agent removed this effect, which was the user's.
    Removed,
    /// The effect's values were copied to every scene (not undoable).
    Copied,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MixChange {
    pub kind: ChangeKind,
    /// The track or bus, as the tools name it: "bus 4 (Group 1)".
    pub channel: String,
    /// The effect, or empty for the channel's own fader.
    pub effect: String,
    /// The effect's slot from 1; 0 for the channel itself.
    pub slot: u64,
    /// The setting: a parameter's name, or "fader".
    pub name: String,
    pub was: String,
    pub now: String,
}

#[derive(Default)]
pub struct MixChanges {
    changes: Vec<MixChange>,
}

/// A value as the user reads it, with its unit.
fn shown(value: &Value, unit: Option<&str>) -> String {
    let text = match value {
        Value::Bool(true) => "on".to_string(),
        Value::Bool(false) => "off".to_string(),
        Value::String(text) => text.clone(),
        Value::Number(number) => {
            let number = number.as_f64().unwrap_or(0.0);
            let rounded = (number * 100.0).round() / 100.0;
            if rounded == rounded.trunc() { format!("{rounded:.0}") } else { format!("{rounded}") }
        }
        other => other.to_string(),
    };
    match unit.filter(|unit| !unit.is_empty() && !unit.starts_with("ratio") && value.is_number()) {
        Some(unit) => format!("{text} {unit}"),
        None => text,
    }
}

impl MixChanges {
    pub fn list(&self) -> &[MixChange] {
        &self.changes
    }

    /// The changes grouped by channel, channels in the order first touched.
    pub fn grouped(&self) -> Vec<MixChange> {
        let mut channels: Vec<&str> = Vec::new();
        for change in &self.changes {
            if !channels.contains(&change.channel.as_str()) {
                channels.push(&change.channel);
            }
        }
        channels.iter().flat_map(|channel| self.changes.iter().filter(move |change| change.channel == *channel).cloned()).collect()
    }

    pub fn clear(&mut self) {
        self.changes.clear();
    }

    fn set(&mut self, channel: &str, effect: &str, slot: u64, name: &str, was: String, now: String) {
        let found = self
            .changes
            .iter()
            .position(|change| change.kind == ChangeKind::Set && change.channel == channel && change.slot == slot && change.name == name);
        match found {
            Some(index) if self.changes[index].was == now => {
                self.changes.remove(index);
            }
            Some(index) => self.changes[index].now = now,
            None if was == now => {}
            None => self.changes.push(MixChange {
                kind: ChangeKind::Set,
                channel: channel.to_string(),
                effect: effect.to_string(),
                slot,
                name: name.to_string(),
                was,
                now,
            }),
        }
    }

    fn mark(&mut self, kind: ChangeKind, channel: &str, effect: &str, slot: u64) {
        self.changes.push(MixChange {
            kind,
            channel: channel.to_string(),
            effect: effect.to_string(),
            slot,
            name: String::new(),
            was: String::new(),
            now: String::new(),
        });
    }

    /// The channel a rack pad's instrument is filed under: the track and the
    /// pad, so two pads' settings of the same name stay two entries.
    fn pad_channel(result: &Value) -> String {
        let channel = result["on"].as_str().unwrap_or_default();
        match result["pad"].as_u64() {
            Some(pad) => format!("{channel} · pad {pad}"),
            None => channel.to_string(),
        }
    }

    /// Take in the successful result of mix tool `tool` called with `input`.
    /// Whether the list changed.
    pub fn record(&mut self, tool: &str, input: &Value, result: &Value) -> bool {
        let before = self.changes.clone();
        let slot = input["slot"].as_u64().unwrap_or(0);
        match tool {
            SET_EFFECT_PARAMS_TOOL => {
                let (channel, effect) = (result["on"].as_str().unwrap_or_default(), result["effect"].as_str().unwrap_or_default());
                for row in result["set"].as_array().into_iter().flatten() {
                    let unit = row["unit"].as_str();
                    let name = row["name"].as_str().unwrap_or_default();
                    self.set(channel, effect, slot, name, shown(&row["was"], unit), shown(&row["value"], unit));
                }
            }
            SET_VOLUME_TOOL => {
                let channel = result["on"].as_str().unwrap_or_default();
                self.set(channel, "", 0, "fader", shown(&result["was"], Some("dB")), shown(&result["volume_db"], Some("dB")));
            }
            SET_INSTRUMENT_PARAMS_TOOL => {
                let channel = &Self::pad_channel(result);
                let id = result["instrument"].as_str().unwrap_or_default();
                // "factory:Drums/808 Kick@1" reads as "808 Kick (instrument)".
                let short = id.rsplit(['/', ':']).next().unwrap_or(id).split('@').next().unwrap_or(id);
                let effect = format!("{short} (instrument)");
                for row in result["set"].as_array().into_iter().flatten() {
                    let unit = row["unit"].as_str();
                    let name = row["name"].as_str().unwrap_or_default();
                    self.set(channel, &effect, INSTRUMENT_SLOT, name, shown(&row["was"], unit), shown(&row["value"], unit));
                }
            }
            WRITE_PATTERN_TOOL => {
                let channel = result["on"].as_str().unwrap_or_default();
                let text = |value: &Value| value.as_str().unwrap_or_default().to_string();
                self.set(channel, "", 0, "pattern", text(&result["was"]), text(&result["pattern"]));
            }
            ADD_MODULATOR_TRACK_TOOL => {
                let channel = format!("track {} ({})", result["track"], result["name"].as_str().unwrap_or_default());
                self.mark(ChangeKind::Added, &channel, "Modulator track", 0);
            }
            PATCH_CABLE_TOOL => {
                let (channel, cable) = (result["on"].as_str().unwrap_or_default(), result["cable"].as_str().unwrap_or_default());
                let state = |value: &Value| if value.as_bool() == Some(true) { "patched" } else { "none" }.to_string();
                self.set(channel, "", 0, &format!("cable {cable}"), state(&result["was"]), state(&result["patched"]));
            }
            TRANSPOSE_TOOL => {
                let channel = &Self::pad_channel(result);
                self.set(channel, "", 0, "transpose", shown(&result["was"], Some("st")), shown(&result["transpose_semitones"], Some("st")));
            }
            ADD_EFFECT_TOOL => {
                let channel = result["to"].as_str().unwrap_or_default();
                self.mark(ChangeKind::Added, channel, result["added"].as_str().unwrap_or_default(), result["slot"].as_u64().unwrap_or(0));
            }
            REMOVE_EFFECT_TOOL => {
                let channel = result["from"].as_str().unwrap_or_default().to_string();
                let own = self
                    .changes
                    .iter()
                    .any(|change| change.kind == ChangeKind::Added && change.channel == channel && change.slot == slot);
                // Nothing said about this slot holds once its effect is gone.
                self.changes.retain(|change| !(change.channel == channel && change.slot == slot));
                if !own {
                    self.mark(ChangeKind::Removed, &channel, result["removed"].as_str().unwrap_or_default(), slot);
                }
            }
            COPY_TO_ALL_SCENES_TOOL => {
                let (channel, effect) = (result["on"].as_str().unwrap_or_default(), result["effect"].as_str().unwrap_or_default());
                if !self.changes.iter().any(|change| change.kind == ChangeKind::Copied && change.channel == channel && change.slot == slot) {
                    self.mark(ChangeKind::Copied, channel, effect, slot);
                }
            }
            _ => {}
        }
        self.changes != before
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn set_result(on: &str, effect: &str, name: &str, was: Value, value: Value) -> Value {
        json!({ "on": on, "effect": effect, "slot": 2, "set": [{ "name": name, "unit": "dB", "value": value, "was": was }] })
    }

    #[test]
    fn a_setting_is_listed_once_from_where_it_started_to_where_it_is() {
        let mut log = MixChanges::default();
        let input = json!({ "bus": 4, "slot": 2 });
        log.record(SET_EFFECT_PARAMS_TOOL, &input, &set_result("bus 4 (Group 1)", "ssl", "makeup", json!(5.9863), json!(3.0)));
        log.record(SET_EFFECT_PARAMS_TOOL, &input, &set_result("bus 4 (Group 1)", "ssl", "makeup", json!(3.0), json!(0.0)));
        assert_eq!(log.list().len(), 1);
        assert_eq!((log.list()[0].was.as_str(), log.list()[0].now.as_str()), ("5.99 dB", "0 dB"));
    }

    #[test]
    fn a_bypass_that_was_restored_is_not_a_change() {
        let mut log = MixChanges::default();
        let input = json!({ "bus": 4, "slot": 1 });
        assert!(log.record(SET_EFFECT_PARAMS_TOOL, &input, &set_result("bus 4", "ES", "enabled", json!(true), json!(false))));
        assert_eq!(log.list()[0].now, "off");
        assert!(log.record(SET_EFFECT_PARAMS_TOOL, &input, &set_result("bus 4", "ES", "enabled", json!(false), json!(true))));
        assert!(log.list().is_empty());
    }

    #[test]
    fn an_effect_added_and_removed_leaves_nothing_but_a_users_effect_removed_shows() {
        let mut log = MixChanges::default();
        log.record(ADD_EFFECT_TOOL, &json!({ "track": 4, "name": "EQ8" }), &json!({ "added": "EQ8", "to": "track 4 (Kick)", "slot": 1 }));
        log.record(
            SET_EFFECT_PARAMS_TOOL,
            &json!({ "track": 4, "slot": 1 }),
            &json!({ "on": "track 4 (Kick)", "effect": "EQ8", "set": [{ "name": "b2 gain", "unit": "dB", "value": -5.0, "was": 0.0 }] }),
        );
        assert_eq!(log.list().len(), 2);
        log.record(REMOVE_EFFECT_TOOL, &json!({ "track": 4, "slot": 1 }), &json!({ "removed": "EQ8", "from": "track 4 (Kick)" }));
        assert!(log.list().is_empty());

        log.record(REMOVE_EFFECT_TOOL, &json!({ "track": 2, "slot": 3 }), &json!({ "removed": "Reverb", "from": "track 2 (Pad)" }));
        assert_eq!((log.list()[0].kind.clone(), log.list()[0].effect.as_str()), (ChangeKind::Removed, "Reverb"));
    }

    #[test]
    fn faders_and_copies_are_recorded() {
        let mut log = MixChanges::default();
        log.record(SET_VOLUME_TOOL, &json!({ "track": 1, "db": -14.2 }), &json!({ "on": "track 1 (Grover)", "volume_db": -14.2, "was": -20.2 }));
        assert_eq!((log.list()[0].name.as_str(), log.list()[0].was.as_str(), log.list()[0].now.as_str()), ("fader", "-20.2 dB", "-14.2 dB"));
        let copy = json!({ "effect": "EQ8", "on": "bus 4 (Group 1)", "copied_to": 33 });
        log.record(COPY_TO_ALL_SCENES_TOOL, &json!({ "bus": 4, "slot": 4 }), &copy);
        assert!(!log.record(COPY_TO_ALL_SCENES_TOOL, &json!({ "bus": 4, "slot": 4 }), &copy));
        assert_eq!(log.list().len(), 2);
        assert!(!log.record("list_mixer", &json!({}), &json!({})));
        log.record(TRANSPOSE_TOOL, &json!({ "track": 6, "semitones": -7 }), &json!({ "on": "track 6 (909)", "transpose_semitones": -7.0, "was": 0.0 }));
        assert_eq!((log.list()[2].name.as_str(), log.list()[2].now.as_str()), ("transpose", "-7 st"));
        log.record(
            SET_INSTRUMENT_PARAMS_TOOL,
            &json!({ "track": 6 }),
            &json!({ "instrument": "factory:Drums/Plaits 909@2", "on": "track 6 (909)", "set": [{ "name": "decay", "value": 0.4, "was": 0.7 }] }),
        );
        assert_eq!((log.list()[3].effect.as_str(), log.list()[3].was.as_str(), log.list()[3].now.as_str()), ("Plaits 909 (instrument)", "0.7", "0.4"));
    }

    #[test]
    fn two_rack_pads_settings_of_one_name_stay_two_changes() {
        let mut log = MixChanges::default();
        let pad = |pad: u64, was: f64, value: f64| {
            json!({ "instrument": "factory:Drums/Plaits 909@2", "on": "track 6 (Kit)", "pad": pad, "set": [{ "name": "decay", "value": value, "was": was }] })
        };
        log.record(SET_INSTRUMENT_PARAMS_TOOL, &json!({ "track": 6, "pad": 1 }), &pad(1, 0.7, 0.4));
        // Pad 2 lands on the value pad 1 started from: not pad 1 put back.
        log.record(SET_INSTRUMENT_PARAMS_TOOL, &json!({ "track": 6, "pad": 2 }), &pad(2, 0.5, 0.7));
        let listed: Vec<_> = log.list().iter().map(|change| (change.channel.as_str(), change.was.as_str(), change.now.as_str())).collect();
        assert_eq!(listed, [("track 6 (Kit) · pad 1", "0.7", "0.4"), ("track 6 (Kit) · pad 2", "0.5", "0.7")]);

        let tune = |pad: u64, was: f64, now: f64| json!({ "on": "track 6 (Kit)", "pad": pad, "transpose_semitones": now, "was": was });
        log.record(TRANSPOSE_TOOL, &json!({ "track": 6, "pad": 1, "semitones": -7 }), &tune(1, 0.0, -7.0));
        log.record(TRANSPOSE_TOOL, &json!({ "track": 6, "pad": 2, "semitones": 0 }), &tune(2, -7.0, 0.0));
        assert_eq!(log.list().iter().filter(|change| change.name == "transpose").count(), 2);
        // Pad 1 put back where it started drops out, pad 2's stays.
        log.record(SET_INSTRUMENT_PARAMS_TOOL, &json!({ "track": 6, "pad": 1 }), &pad(1, 0.4, 0.7));
        assert_eq!(log.list().iter().filter(|change| change.name == "decay").count(), 1);
    }
}
