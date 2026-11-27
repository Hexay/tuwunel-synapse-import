//! The log's view of [`Report::skipped`](super::Report): one line per kind of
//! skip with its count and a few samples, so a million skipped media files
//! don't flood the log. The JSON report keeps every line.

use std::collections::BTreeMap;

use tuwunel_core::warn;

const SAMPLES: usize = 3;

pub(super) fn log(skipped: &[String]) {
	for (kind, (count, samples)) in kinds(skipped) {
		warn!(count, "Not imported: {kind}; e.g. {}", samples.join(" | "));
	}
}

/// Skips by [`kind`], each with its count and first samples.
pub(super) fn kinds(skipped: &[String]) -> BTreeMap<String, (usize, Vec<&str>)> {
	let mut kinds: BTreeMap<String, (usize, Vec<&str>)> = BTreeMap::new();
	for why in skipped {
		let (count, samples) = kinds.entry(kind(why)).or_default();
		*count = count.saturating_add(1);
		if samples.len() < SAMPLES {
			samples.push(why);
		}
	}

	kinds
}

/// A skip line with its row's identifiers blanked: Matrix IDs, quoted
/// values, numbers and anything that looks like a generated ID.
pub(super) fn kind(why: &str) -> String {
	why.split(' ')
		.map(|word| {
			let core = word.trim_end_matches([':', ',', ';', '.', ')']);
			let tail = word.get(core.len()..).unwrap_or_default();
			let possessive = core.strip_suffix("'s");
			let id = possessive.unwrap_or(core);
			if is_identifier(id) {
				format!("…{}{tail}", if possessive.is_some() { "'s" } else { "" })
			} else {
				word.to_owned()
			}
		})
		.collect::<Vec<_>>()
		.join(" ")
}

fn is_identifier(word: &str) -> bool {
	let sigil = word.starts_with(['@', '!', '$', '#', '+']) && word.len() > 1;
	let quoted = word.starts_with(['"', '\'', '`']);
	let numeric = word.chars().any(|c| c.is_ascii_digit());
	let generated = word.len() >= 16
		&& word
			.chars()
			.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');

	sigil || quoted || numeric || generated || word.starts_with("mxc://")
}

#[cfg(test)]
mod tests {
	use super::{kind, kinds};

	#[test]
	fn identifiers_are_blanked() {
		assert_eq!(
			kind(
				"media GerZNDnDZVjsWlytpQDzhQZX: cannot read its file: No such file or directory"
			),
			kind(
				"media AbCdEfGhIjKlMnOpQrStUvWx: cannot read its file: No such file or directory"
			),
		);
		assert_eq!(
			kind("@alice:fixture.test's notification for $abc: the event wasn't imported"),
			"…'s notification for …: the event wasn't imported"
		);
		assert_eq!(kind("pusher 12 of @bob:x: bad"), "pusher … of …: bad");
	}

	#[test]
	fn kinds_count_and_sample() {
		let skipped: Vec<String> = (0..10)
			.map(|n| format!("media abcdefghijklmnopqrst{n}: quarantined in Synapse"))
			.chain(["guest @1:x skipped".to_owned()])
			.collect();

		let kinds = kinds(&skipped);
		assert_eq!(kinds.len(), 2);
		let (count, samples) = &kinds["media …: quarantined in Synapse"];
		assert_eq!((*count, samples.len()), (10, 3));
	}
}
