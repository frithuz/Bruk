//! Full Claude model IDs, which ask for one version of a model whatever entry an agent lists it
//! under.

/// Whether `model` is the full ID of one version of a Claude model (`claude-opus-5-5`), rather
/// than an alias (`opus`) the provider can move to another version. A session asked for one runs
/// on that version or doesn't open.
pub fn pins_model_version(model: &str) -> bool {
    Pin::parse(model).is_some()
}

/// The value among `offered` (each entry's value and label) that stands for `wanted`: the entry
/// with that value, or for a full version ID ([`pins_model_version`]), one labelled as that
/// version (`opus`, labelled `Opus 5.5`, for `claude-opus-5-5`). An entry whose own ID is of
/// another version isn't one, whatever its label says.
pub fn offered_model<'a>(
    wanted: &str,
    offered: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Option<&'a str> {
    let wanted = wanted.trim();
    let name = Pin::parse(wanted)
        .filter(|pin| !pin.exact)
        .map(|pin| pin.version);
    let mut labelled = None;
    for (value, label) in offered {
        if value == wanted {
            return Some(value);
        }
        if labelled.is_none()
            && name.as_ref().is_some_and(|name| {
                *name == plain_label(label)
                    && Pin::parse(value).is_none_or(|own| own.version == *name)
            })
        {
            labelled = Some(value);
        }
    }
    labelled
}

/// A label as [`Pin::version`] has it: in lower case, without the `Claude` some start with.
fn plain_label(label: &str) -> String {
    let label = label.trim().to_ascii_lowercase();
    match label.strip_prefix("claude ") {
        Some(name) => name.trim_start().to_owned(),
        None => label,
    }
}

struct Pin {
    /// The version as labels name it, in lower case (`opus 5.5`).
    version: String,
    /// Whether the ID says more than labels do, a release date or a variant (`[1m]`), so that only
    /// its own entry matches it.
    exact: bool,
}

impl Pin {
    fn parse(model: &str) -> Option<Self> {
        let model = model.trim().to_ascii_lowercase();
        let id = model.strip_prefix("claude-")?;
        // Vertex AI puts the release date after an `@`.
        let (id, mut exact) = match id.split_once(['[', '@']) {
            Some((id, _)) => (id, true),
            None => (id, false),
        };
        let (mut words, mut numbers) = (Vec::new(), Vec::new());
        for part in id.split('-') {
            if part.is_empty() || part == "latest" {
                return None;
            }
            if !part.chars().all(|c| c.is_ascii_digit() || c == '.') {
                words.push(part);
            } else if part.len() == 8 && !part.contains('.') {
                exact = true;
            } else {
                numbers.push(part);
            }
        }
        if words.is_empty() || numbers.is_empty() {
            return None;
        }
        Some(Self {
            version: format!("{} {}", words.join(" "), numbers.join(".")),
            exact,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_version_ids_are_pins_and_aliases_are_not() {
        for pin in [
            "claude-opus-5-5",
            "claude-opus-5",
            "claude-3-5-haiku-20241022",
            "claude-opus-5-5[1m]",
        ] {
            assert!(pins_model_version(pin), "{pin}");
        }
        for alias in [
            "opus",
            "opus[1m]",
            "default",
            "claude-opus",
            "claude-opus-5-latest",
            "gpt-5.5",
        ] {
            assert!(!pins_model_version(alias), "{alias}");
        }
    }

    #[test]
    fn a_pin_takes_its_own_entry_or_the_one_labelled_as_its_version() {
        let alias = [("default", "Default"), ("opus", "Opus 5.5")];
        assert_eq!(offered_model("claude-opus-5-5", alias), Some("opus"));
        assert_eq!(offered_model("claude-opus-5", alias), None);
        assert_eq!(offered_model("claude-opus-5-5[1m]", alias), None);
        assert_eq!(offered_model("claude-opus-5-5-20260101", alias), None);
        assert_eq!(offered_model("opus", alias), Some("opus"));
        assert_eq!(offered_model("Opus 5.5", alias), None);

        let both = [("opus", "Claude Opus 5.5"), ("claude-opus-5-5", "Opus 5.5")];
        assert_eq!(
            offered_model("claude-opus-5-5", both),
            Some("claude-opus-5-5")
        );
        let larger = [("opus[1m]", "Opus 5.5 (1M context)")];
        assert_eq!(offered_model("claude-opus-5-5", larger), None);
    }

    #[test]
    fn a_label_doesnt_make_another_versions_id_the_pinned_one() {
        let pin = "claude-opus-5-5";
        for other in ["claude-opus-5-6", "claude-opus-5", "claude-sonnet-5-5"] {
            assert_eq!(offered_model(pin, [(other, "Opus 5.5")]), None, "{other}");
            let both = [(other, "Opus 5.5"), ("opus", "Opus 5.5")];
            assert_eq!(offered_model(pin, both), Some("opus"), "{other}");
        }
        for same in ["claude-opus-5-5-20260101", "claude-opus-5-5@20260101"] {
            assert_eq!(offered_model(pin, [(same, "Opus 5.5")]), Some(same));
        }
    }
}
