//! Writing tuned knob values back into a `deflook` source file
//! (`content/packages/alez.spore/src/kit.lisp`).
//!
//! A look's knobs are `(name default [min max])` forms, grouped:
//!
//! ```lisp
//! (deflook spore-look
//!   :knobs ((shape (goo  0.176 0.02 0.6))
//!           (skin  (ink  (rgba 0 0 0 1)))))
//! ```
//!
//! Saving replaces only the text of each edited default, so comments, order
//! and columns stay as written.

use super::theme_file::{Token, form_end, tokenize};

/// A knob's new default.
#[derive(Clone, Debug, PartialEq)]
pub enum KnobValue {
    Number(f64),
    Color([f64; 4]),
}

/// One knob's new default, by the group and name it is declared under.
#[derive(Clone, Debug, PartialEq)]
pub struct KnobEdit {
    pub group: String,
    pub knob: String,
    pub value: KnobValue,
}

/// `value` to four decimals, without trailing zeros.
fn format_number(value: f64) -> String {
    let text = format!("{value:.4}");
    let text = text.trim_end_matches('0').trim_end_matches('.');
    if text == "-0" { "0" } else { text }.to_string()
}

fn format_value(value: &KnobValue) -> String {
    match value {
        KnobValue::Number(value) => format_number(*value),
        KnobValue::Color(channels) => {
            format!("(rgba {})", channels.map(|channel| format!("{channel:.3}")).join(" "))
        }
    }
}

/// `text` with each edit written into the `:knobs` of `(deflook LOOK …)`.
/// An edit naming a knob the look does not declare is an error, and nothing
/// is changed.
pub fn apply_knob_edits(text: &str, look: &str, edits: &[KnobEdit]) -> Result<String, String> {
    let tokens = tokenize(text);
    let atom = |index: usize| match tokens.get(index) {
        Some((Token::Atom, start, end)) => Some(&text[*start..*end]),
        _ => None,
    };
    // The forms directly inside the list that opens at `open`.
    let children = |open: usize| -> Vec<usize> {
        let mut out = Vec::new();
        let mut at = open + 1;
        while let Some(end) = form_end(&tokens, at) {
            out.push(at);
            at = end;
        }
        out
    };
    let is_list = |index: usize| tokens.get(index).is_some_and(|token| token.0 == Token::Open);

    let deflook = (0..tokens.len())
        .find(|&i| is_list(i) && atom(i + 1) == Some("deflook") && atom(i + 2) == Some(look))
        .ok_or_else(|| format!("no (deflook {look} …) form"))?;
    let clauses = children(deflook);
    let knobs = clauses
        .windows(2)
        .find(|pair| atom(pair[0]) == Some(":knobs") && is_list(pair[1]))
        .map(|pair| pair[1])
        .ok_or_else(|| format!("{look} has no :knobs list"))?;

    let mut splices = Vec::with_capacity(edits.len());
    for edit in edits {
        let value = children(knobs)
            .into_iter()
            .filter(|&group| is_list(group) && atom(group + 1) == Some(edit.group.as_str()))
            .flat_map(|group| children(group))
            .find(|&knob| is_list(knob) && atom(knob + 1) == Some(edit.knob.as_str()))
            .and_then(|knob| children(knob).get(1).copied())
            .ok_or_else(|| format!("{look} has no knob {} in group {}", edit.knob, edit.group))?;
        let end = form_end(&tokens, value).ok_or("unbalanced knob value")?;
        splices.push((tokens[value].1, tokens[end - 1].2, format_value(&edit.value)));
    }
    splices.sort_by(|a, b| b.0.cmp(&a.0));
    let mut out = text.to_string();
    for (start, end, mut replacement) in splices {
        // Keep the column of what follows on the line when there is room.
        let followed = out[end..].starts_with(' ');
        let width = end - start;
        if followed && replacement.len() < width {
            replacement.push_str(&" ".repeat(width - replacement.len()));
        }
        out.replace_range(start..end, &replacement);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOOK: &str = "\
(def goo 9)
(deflook other :knobs ((shape (goo 1 0 2))))
(deflook blob
  :size (4 4)
  :knobs
  ((shape (goo   0.17651 0.02 0.6) ; how gummy
          (lobes 2       0 4))
   (skin  (ink   (rgba 0 0 0 1)))))
";

    fn number(group: &str, knob: &str, value: f64) -> KnobEdit {
        KnobEdit { group: group.into(), knob: knob.into(), value: KnobValue::Number(value) }
    }

    #[test]
    fn knob_edits_change_only_the_named_looks_defaults() {
        let ink = KnobEdit {
            group: "skin".into(),
            knob: "ink".into(),
            value: KnobValue::Color([0.25, 0.5, 1.0, 1.0]),
        };
        let out =
            apply_knob_edits(LOOK, "blob", &[number("shape", "goo", 0.25), ink, number("shape", "lobes", 1.23456)])
                .unwrap();
        assert_eq!(
            out,
            LOOK.replace("0.17651 0.02 0.6) ;", "0.25    0.02 0.6) ;")
                .replace("lobes 2       0", "lobes 1.2346       0")
                .replace("(rgba 0 0 0 1)", "(rgba 0.250 0.500 1.000 1.000)")
        );
    }

    #[test]
    fn an_unknown_look_or_knob_is_an_error() {
        assert!(apply_knob_edits(LOOK, "nope", &[]).unwrap_err().contains("deflook nope"));
        let error = apply_knob_edits(LOOK, "blob", &[number("skin", "goo", 1.0)]).unwrap_err();
        assert!(error.contains("no knob goo in group skin"), "{error}");
    }
}
