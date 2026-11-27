//! SQLite stores whatever a column is given, whatever type it declares, where
//! PostgreSQL would have refused it. A row holding a value its column can't
//! hold is set aside and reported, so one bad row doesn't stop the import.

use rusqlite::Statement;

use super::super::Value;

/// What a column's declared type admits, by SQLite's affinity rules
/// (<https://sqlite.org/datatype3.html#determination_of_column_affinity>).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Declared {
	/// INTEGER affinity, and BOOLEAN, which Synapse fills with 0 and 1.
	Integer,
	/// TEXT affinity: UTF-8 text, as both Synapse and the import read it.
	Text,
	/// Anything else, BLOB and NUMERIC (`bytea`) among them: not checked.
	Any,
}

impl Declared {
	fn of(decl: Option<&str>) -> Self {
		let decl = decl.unwrap_or_default().to_ascii_uppercase();
		if decl.contains("INT") || decl.contains("BOOL") {
			Self::Integer
		} else if ["CHAR", "CLOB", "TEXT"]
			.iter()
			.any(|text| decl.contains(text))
		{
			Self::Text
		} else {
			Self::Any
		}
	}

	/// What `value` is instead, if this column can't hold it.
	fn mismatch(self, value: &Value) -> Option<&'static str> {
		match (self, value) {
			| (_, Value::Null) | (Self::Any, _) | (Self::Integer, Value::Int(_) | Value::Bool(_)) =>
				None,
			| (Self::Text, Value::Text(_)) => None,
			| (Self::Text, Value::Bytes(bytes)) if std::str::from_utf8(bytes).is_ok() => None,
			| (Self::Text, Value::Bytes(_)) => Some("bytes that aren't UTF-8"),
			| (_, Value::Real(_)) => Some("a real number"),
			| (_, Value::Text(_)) => Some("text"),
			| (_, Value::Bytes(_)) => Some("a blob"),
			| (_, Value::Int(_) | Value::Bool(_)) => Some("an integer"),
			| (_, Value::TextArray(_)) => Some("an array"),
		}
	}
}

/// A query's result columns, as their tables declare them.
pub(super) struct Columns {
	columns: Vec<Column>,
}

struct Column {
	declared: Declared,
	/// `table.column`, or the result's name for an expression.
	label: String,
	/// An ID column, whose value may name the row in a report; others might
	/// hold secrets.
	names_row: bool,
}

impl Columns {
	pub(super) fn of(statement: &Statement<'_>) -> Self {
		let origins = statement.columns_with_metadata();
		let columns = statement
			.columns()
			.iter()
			.zip(origins)
			.map(|(column, origin)| {
				let origin_name = origin.origin_name().unwrap_or_default();
				Column {
					declared: Declared::of(column.decl_type()),
					label: match origin.table_name() {
						| Some(table) => format!("{table}.{origin_name}"),
						| None => column.name().to_owned(),
					},
					names_row: origin_name == "name" || origin_name.ends_with("_id"),
				}
			})
			.collect();

		Self { columns }
	}

	/// Why the row can't be read, if a value doesn't fit its column.
	pub(super) fn problem(&self, values: &[Value]) -> Option<String> {
		let (column, what) = self
			.columns
			.iter()
			.zip(values)
			.find_map(|(column, value)| Some((column, column.declared.mismatch(value)?)))?;

		let row = self
			.columns
			.first()
			.filter(|first| first.names_row)
			.zip(values.first())
			.and_then(|(_, value)| match value {
				| Value::Text(text) => Some(format!(" {text:?}")),
				| _ => None,
			})
			.unwrap_or_default();

		Some(format!(
			"Synapse's SQLite row{row}: {} holds {what}, which a {:?} column can't; the row was \
			 skipped",
			column.label, column.declared
		))
	}
}

#[cfg(test)]
mod tests {
	use super::{Declared, Value};

	#[test]
	fn declared_types_follow_sqlite_affinity() {
		assert_eq!(Declared::of(Some("BIGINT")), Declared::Integer);
		assert_eq!(Declared::of(Some("smallint")), Declared::Integer);
		assert_eq!(Declared::of(Some("BOOLEAN")), Declared::Integer);
		assert_eq!(Declared::of(Some("TEXT")), Declared::Text);
		assert_eq!(Declared::of(Some("VARCHAR(255)")), Declared::Text);
		assert_eq!(Declared::of(Some("bytea")), Declared::Any);
		assert_eq!(Declared::of(None), Declared::Any);
	}

	#[test]
	fn mismatches_are_named() {
		assert_eq!(Declared::Integer.mismatch(&Value::Int(1)), None);
		assert_eq!(Declared::Integer.mismatch(&Value::Null), None);
		assert_eq!(Declared::Integer.mismatch(&Value::Text("x".into())), Some("text"));
		assert_eq!(Declared::Integer.mismatch(&Value::Real(1.5)), Some("a real number"));
		assert_eq!(Declared::Text.mismatch(&Value::Bytes(b"ok".to_vec())), None);
		assert_eq!(
			Declared::Text.mismatch(&Value::Bytes(vec![0xff])),
			Some("bytes that aren't UTF-8")
		);
		assert_eq!(Declared::Any.mismatch(&Value::Bytes(vec![0xff])), None);
	}
}
