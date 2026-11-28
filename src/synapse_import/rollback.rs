//! What starting Synapse again would break, once tuwunel has served after an
//! import, and the SQL that makes it safe.
//!
//! One-time keys claimed on tuwunel are deleted from Synapse, so it can't hand
//! them out a second time, and fallback keys used on tuwunel are marked used.
//! The rest (refreshed sessions, new devices and accounts) has no way back and
//! is listed for the operator. Read-only on both sides; see
//! docs/deploying/rolling-back-to-synapse.md.

mod keys;
mod sessions;
mod signing_key;

use std::{fmt::Write as _, path::Path};

use ruma::{OwnedDeviceId, OwnedUserId};
use serde::Serialize;
use tuwunel_core::{Result, err, info, warn};
use tuwunel_service::Services;

pub use self::signing_key::{OldSigningKey, SigningKeyChange};
use super::{Import, mas::Mas, private_file::write_private, source::Source};

#[derive(Debug, Default, Serialize)]
pub struct Rollback {
	/// Sessions whose Synapse refresh token tuwunel has rotated: on Synapse the
	/// client holds a token Synapse never issued, so it is logged out.
	pub refreshed_sessions: Vec<Session>,

	/// Synapse sessions tuwunel no longer has (logged out, deleted): they come
	/// back on Synapse.
	pub removed_sessions: Vec<Session>,

	/// Sessions made on tuwunel, which Synapse never had: logged out.
	pub new_sessions: Vec<Session>,

	/// Accounts registered on tuwunel: gone on Synapse.
	pub new_users: Vec<OwnedUserId>,

	/// One-time keys tuwunel handed out; deleted from Synapse by the SQL.
	pub claimed_one_time_keys: Vec<Key>,

	/// Fallback keys tuwunel handed out; marked used in Synapse by the SQL.
	pub used_fallback_keys: Vec<Key>,

	/// Set when tuwunel rotated the signing key: Synapse's config must change.
	pub signing_key: Option<SigningKeyChange>,
}

#[derive(Debug, Serialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct Session {
	pub user_id: OwnedUserId,
	pub device_id: OwnedDeviceId,
}

#[derive(Debug, Serialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct Key {
	pub user_id: OwnedUserId,
	pub device_id: OwnedDeviceId,
	pub algorithm: String,
	pub key_id: String,
}

/// Compares Synapse's database, as the import left it, with tuwunel's now.
pub async fn rollback(services: &Services, import: &Import) -> Result<Rollback> {
	let source = Source::connect(&import.synapse_db).await?;
	let mas = Mas::connect(import).await?;
	let mut rollback = Rollback::default();

	sessions::compare(services, &source, mas.as_ref(), &mut rollback).await?;
	keys::compare(services, &source, &mut rollback).await?;
	rollback.signing_key = signing_key::compare(services, import).await?;
	if let Some(change) = &rollback.signing_key {
		warn!(
			"Tuwunel signs with {}, not Synapse's {}: give Synapse Tuwunel's signing key and \
			 the report's old_signing_keys before starting it",
			change.tuwunel_key_id, change.synapse_key_id
		);
	}

	info!(
		refreshed = rollback.refreshed_sessions.len(),
		removed = rollback.removed_sessions.len(),
		new_sessions = rollback.new_sessions.len(),
		new_users = rollback.new_users.len(),
		claimed_one_time_keys = rollback.claimed_one_time_keys.len(),
		used_fallback_keys = rollback.used_fallback_keys.len(),
		"Rollback to Synapse assessed"
	);

	Ok(rollback)
}

impl Rollback {
	/// Writes the report as JSON to `path`, and the SQL beside it as .sql.
	pub fn write(&self, path: &Path) -> Result {
		let json = serde_json::to_vec_pretty(self).expect("the report serializes");
		write_private(path, &json)
			.map_err(|e| err!("Cannot write the rollback report to {}: {e}", path.display()))?;

		let sql_path = path.with_extension("sql");
		write_private(&sql_path, self.sql().as_bytes())
			.map_err(|e| err!("Cannot write the rollback SQL to {}: {e}", sql_path.display()))
	}

	/// Run against Synapse's database, with Synapse stopped, before starting it.
	#[must_use]
	pub fn sql(&self) -> String {
		let mut sql = String::from(
			"-- tuwunel --import-rollback-report: apply to Synapse's database while Synapse is \
			 stopped.\nBEGIN;\n",
		);

		let statements = [
			("DELETE FROM e2e_one_time_keys_json", &self.claimed_one_time_keys),
			("UPDATE e2e_fallback_keys_json SET used = TRUE", &self.used_fallback_keys),
		];

		for (statement, keys) in statements {
			for key in keys {
				_ = match key_condition(key) {
					| Some(condition) => writeln!(sql, "{statement} WHERE {condition};"),
					| None => writeln!(
						sql,
						"-- left out: a key of {} whose IDs hold a backslash; see the JSON \
						 report",
						key.user_id
					),
				};
			}
		}

		sql.push_str("COMMIT;\n");
		sql
	}
}

fn key_condition(key: &Key) -> Option<String> {
	Some(format!(
		"user_id = {} AND device_id = {} AND algorithm = {} AND key_id = {}",
		quote(key.user_id.as_str())?,
		quote(key.device_id.as_str())?,
		quote(&key.algorithm)?,
		quote(&key.key_id)?,
	))
}

/// A SQL string literal; device IDs are client-chosen. None for a backslash,
/// an escape on PostgreSQL with `standard_conforming_strings` off, and a plain
/// character elsewhere: no one literal means the same on both.
fn quote(value: &str) -> Option<String> {
	(!value.contains('\\')).then(|| format!("'{}'", value.replace('\'', "''")))
}

#[cfg(test)]
mod tests {
	use ruma::{owned_device_id, owned_user_id};

	use super::{Key, Rollback, quote};

	#[test]
	fn quotes_are_doubled_and_backslashes_refused() {
		assert_eq!(quote("it's").as_deref(), Some("'it''s'"));
		assert_eq!(quote("x\\'; DELETE FROM users; --"), None);
	}

	#[test]
	fn a_key_with_a_backslash_is_left_out_of_the_sql() {
		let rollback = Rollback {
			claimed_one_time_keys: vec![Key {
				user_id: owned_user_id!("@a:example.com"),
				device_id: owned_device_id!("x\\'; DELETE FROM users; --"),
				algorithm: "signed_curve25519".to_owned(),
				key_id: "AAAAAQ".to_owned(),
			}],
			..Rollback::default()
		};

		let sql = rollback.sql();
		assert!(!sql.contains("DELETE FROM users"), "{sql}");
		assert!(sql.contains("-- left out: a key of @a:example.com"), "{sql}");
	}

	#[test]
	fn sql_deletes_claimed_and_marks_used_keys_in_one_transaction() {
		let key = |algorithm: &str, key_id: &str| Key {
			user_id: owned_user_id!("@a:example.com"),
			device_id: owned_device_id!("DEV'1"),
			algorithm: algorithm.to_owned(),
			key_id: key_id.to_owned(),
		};

		let rollback = Rollback {
			claimed_one_time_keys: vec![key("signed_curve25519", "AAAAAQ")],
			used_fallback_keys: vec![key("signed_curve25519", "AAAAHg")],
			..Rollback::default()
		};

		let sql = rollback.sql();
		assert!(sql.contains(
			"DELETE FROM e2e_one_time_keys_json WHERE user_id = '@a:example.com' AND device_id \
			 = 'DEV''1' AND algorithm = 'signed_curve25519' AND key_id = 'AAAAAQ';"
		));
		assert!(sql.contains("UPDATE e2e_fallback_keys_json SET used = TRUE"));
		assert!(sql.contains("\nBEGIN;\n") && sql.ends_with("COMMIT;\n"));
	}
}
