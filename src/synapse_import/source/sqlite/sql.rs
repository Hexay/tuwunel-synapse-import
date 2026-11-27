//! The text SQLite is handed: queries rewritten from PostgreSQL's placeholders,
//! the database's `file:` URI, and hex for the `md5` function.

use std::{fmt::Write, path::Path};

/// PostgreSQL's `$1` as SQLite's `?1`, which binds by number as `$1` does.
/// SQLite would read `$1` as a name, numbered by first appearance instead.
/// Quoted strings and identifiers are copied as they are; comments aren't
/// recognised, so a query mustn't quote or number anything inside one.
pub(super) fn placeholders(sql: &str) -> String {
	let mut out = String::with_capacity(sql.len());
	let mut quote = None;
	let mut chars = sql.chars().peekable();
	while let Some(c) = chars.next() {
		match quote {
			// A doubled quote closes and reopens, which reads the same.
			| Some(open) if c == open => quote = None,
			| Some(_) => {},
			| None if c == '\'' || c == '"' => quote = Some(c),
			| None if c == '$' && chars.peek().is_some_and(char::is_ascii_digit) => {
				out.push('?');
				continue;
			},
			| None => {},
		}

		out.push(c);
	}

	out
}

/// A `file:` URI for `path`, escaping what a URI would read otherwise, and
/// non-ASCII bytes, which SQLite decodes back.
pub(super) fn uri(path: &Path) -> String {
	let path = path.to_string_lossy();
	let mut uri = String::from("file:");
	for byte in path.bytes() {
		match byte {
			| b'%' | b'?' | b'#' | 0x80.. =>
				write!(uri, "%{byte:02X}").expect("writing to a String"),
			| _ => uri.push(char::from(byte)),
		}
	}

	uri.push_str("?mode=ro&immutable=1");
	uri
}

pub(super) fn hex(bytes: &[u8]) -> String {
	bytes
		.iter()
		.fold(String::with_capacity(bytes.len().saturating_mul(2)), |mut hex, byte| {
			write!(hex, "{byte:02x}").expect("writing to a String");
			hex
		})
}

#[cfg(test)]
mod tests {
	use std::path::Path;

	use super::{hex, placeholders, uri};

	#[test]
	fn placeholders_number_like_postgres() {
		assert_eq!(
			placeholders("SELECT 1 FROM t WHERE a = $2 AND b = $1 AND c = $10"),
			"SELECT 1 FROM t WHERE a = ?2 AND b = ?1 AND c = ?10"
		);
		assert_eq!(placeholders("SELECT '$' || x"), "SELECT '$' || x");
	}

	#[test]
	fn placeholders_leave_quoted_text_alone() {
		assert_eq!(
			placeholders(r#"SELECT '$1', "$2", $3, 'it''s $4', $5"#),
			r#"SELECT '$1', "$2", ?3, 'it''s $4', ?5"#
		);
		assert_eq!(placeholders("SELECT 'unclosed $1"), "SELECT 'unclosed $1");
	}

	#[test]
	fn uri_escapes_what_a_uri_reads() {
		assert_eq!(
			uri(Path::new("/data/home?server#1%.db")),
			"file:/data/home%3Fserver%231%25.db?mode=ro&immutable=1"
		);
		assert_eq!(uri(Path::new("/é.db")), "file:/%C3%A9.db?mode=ro&immutable=1");
	}

	#[test]
	fn hex_is_lowercase() {
		assert_eq!(hex(&[0x00, 0xab, 0xff]), "00abff");
	}
}
