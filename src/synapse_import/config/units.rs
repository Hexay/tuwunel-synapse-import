//! Synapse's size and duration values: a number, or a string with one suffix.

use serde_yaml::Value;

/// Bytes. Synapse's `parse_size` knows only K and M (powers of 1024).
pub(super) fn size(value: &Value) -> Option<u64> {
	match value {
		| Value::Number(n) => n.as_u64(),
		| Value::String(s) => {
			const KIB: u64 = 1024;
			const MIB: u64 = KIB * KIB;

			let (digits, unit) = match s.trim().strip_suffix('K') {
				| Some(digits) => (digits, KIB),
				| None => match s.trim().strip_suffix('M') {
					| Some(digits) => (digits, MIB),
					| None => (s.trim(), 1),
				},
			};

			digits.parse::<u64>().ok()?.checked_mul(unit)
		},
		| _ => None,
	}
}

/// Milliseconds: a bare number is milliseconds already.
pub(super) fn duration_ms(value: &Value) -> Option<u64> {
	const SECOND: u64 = 1000;
	const MINUTE: u64 = 60 * SECOND;
	const HOUR: u64 = 60 * MINUTE;
	const DAY: u64 = 24 * HOUR;
	const WEEK: u64 = 7 * DAY;
	const YEAR: u64 = 365 * DAY;

	match value {
		| Value::Number(n) => n.as_u64(),
		| Value::String(s) => {
			let s = s.trim();
			let suffix = s.chars().last()?;
			let unit = match suffix {
				| 's' => SECOND,
				| 'm' => MINUTE,
				| 'h' => HOUR,
				| 'd' => DAY,
				| 'w' => WEEK,
				| 'y' => YEAR,
				| _ => return s.parse().ok(),
			};

			s.strip_suffix(suffix)?
				.parse::<u64>()
				.ok()?
				.checked_mul(unit)
		},
		| _ => None,
	}
}

#[cfg(test)]
mod tests {
	use serde_yaml::Value;

	use super::{duration_ms, size};

	fn yaml(s: &str) -> Value { serde_yaml::from_str(s).expect("yaml") }

	#[test]
	fn sizes_as_synapse_parses_them() {
		assert_eq!(size(&yaml("50M")), Some(50 * 1024 * 1024));
		assert_eq!(size(&yaml("10K")), Some(10 * 1024));
		assert_eq!(size(&yaml("1234")), Some(1234));
		assert_eq!(size(&yaml("\"1234\"")), Some(1234));
		assert_eq!(size(&yaml("1G")), None);
		assert_eq!(size(&yaml("[1]")), None);
	}

	#[test]
	fn durations_as_synapse_parses_them() {
		assert_eq!(duration_ms(&yaml("1h")), Some(3_600_000));
		assert_eq!(duration_ms(&yaml("1d")), Some(86_400_000));
		assert_eq!(duration_ms(&yaml("30s")), Some(30_000));
		assert_eq!(duration_ms(&yaml("86400000")), Some(86_400_000));
		assert_eq!(duration_ms(&yaml("\"500\"")), Some(500));
		assert_eq!(duration_ms(&yaml("1x")), None);
	}
}
