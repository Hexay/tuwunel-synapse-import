//! The pure halves of the preflight checks: facts in, refusal wording out.

use std::path::Path;

use ruma::signatures::Ed25519KeyPair;
use tuwunel_service::server_keys::read_synapse_key_file;

use super::SUPPORTED_SCHEMA;

pub(super) fn server_name_problem(synapse: &str, ours: &str) -> Option<String> {
	(synapse != ours).then(|| {
		format!(
			"Synapse's server_name is {synapse}, but this server's is {ours}; they must be the \
			 same"
		)
	})
}

pub(super) fn signing_key_problem(synapse_key: &Path, ours: &Ed25519KeyPair) -> Option<String> {
	let synapse = match read_synapse_key_file(synapse_key) {
		| Ok((keypair, ..)) => keypair,
		| Err(e) => return Some(format!("Synapse's signing key: {e}")),
	};

	let same = ours.version() == synapse.version() && ours.public_key() == synapse.public_key();
	(!same).then(|| {
		format!(
			"this server's signing key is ed25519:{}, not Synapse's ed25519:{}; set \
			 signing_key_path = \"{}\" and use a new database",
			ours.version(),
			synapse.version(),
			synapse_key.display()
		)
	})
}

/// With MAS, Synapse's own password hashes are stale and its pepper unused, so
/// the pepper is compared only without it.
pub(super) fn auth_problem(
	delegates: bool,
	mas_given: bool,
	our_pepper: Option<&str>,
	synapse_pepper: Option<&str>,
) -> Option<String> {
	match (delegates, mas_given) {
		| (true, false) => Some(
			"Synapse delegates logins to the Matrix Authentication Service; pass its database \
			 and config with --mas-db and --mas-config"
				.into(),
		),
		| (false, true) => Some(
			"--mas-db was given, but Synapse doesn't delegate logins to the Matrix \
			 Authentication Service"
				.into(),
		),
		| (true, true) => None,
		| (false, false) => (our_pepper != synapse_pepper).then(|| {
			"authentication.imported_bcrypt_pepper must be set to Synapse's \
			 password_config.pepper (or both unset)"
				.into()
		}),
	}
}

pub(super) fn schema_problem(schema: i32) -> Option<String> {
	(!SUPPORTED_SCHEMA.contains(&schema)).then(|| {
		format!(
			"Synapse database schema {schema} is not supported (supported: {}-{})",
			SUPPORTED_SCHEMA.start(),
			SUPPORTED_SCHEMA.end()
		)
	})
}

pub(super) fn unfinished_problem(table: &str, why: &str, rows: i64) -> Option<String> {
	(rows > 0).then(|| format!("{table} isn't empty: {why}. Let Synapse finish, then stop it"))
}

/// Synapse finishes a partial-state join only while a resident server answers;
/// one that never will needs the operator to give the room up.
pub(super) fn partial_state_problem(rooms: &[String]) -> Option<String> {
	(!rooms.is_empty()).then(|| {
		format!(
			"partial_state_rooms isn't empty: {} room(s) were joined with partial state and \
			 Synapse is still fetching their full state ({}). Start Synapse and wait for them \
			 to finish; if a room's other servers are gone, leave it (POST \
			 /_matrix/client/v3/rooms/<room>/leave) or delete it with the admin API (DELETE \
			 /_synapse/admin/v2/rooms/<room>, \"purge\": true), then stop Synapse",
			rooms.len(),
			rooms.join(", ")
		)
	})
}

/// `users` counts the server user that a fresh database creates.
pub(super) fn target_problems(
	server_user: &str,
	taken: bool,
	resuming: bool,
	users: usize,
) -> Vec<String> {
	let mut problems = Vec::new();
	if taken {
		problems.push(format!(
			"Synapse has a user {server_user}, which is this server's own server user; set \
			 server_user_localpart to a name Synapse doesn't use, in a new database"
		));
	}

	if !resuming && users > 1 {
		problems.push("this tuwunel database already has users; import into a new one".into());
	}

	problems
}
