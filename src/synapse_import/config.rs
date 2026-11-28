//! The parts of Synapse's homeserver.yaml the import reads.

mod audit;
mod files;
pub(crate) mod jinja;
mod modes;
mod translate;
mod units;

use std::{collections::BTreeMap, fmt, path::PathBuf};

use ruma::OwnedServerName;
use serde::Deserialize;
use serde_yaml::{Mapping, Value};
use tuwunel_core::{Result, err};

pub(super) use self::audit::Audit;

#[derive(Debug, Deserialize)]
pub(super) struct SynapseConfig {
	pub(super) server_name: OwnedServerName,
	pub(super) signing_key_path: PathBuf,
	#[serde(default = "default_media_store_path")]
	pub(super) media_store_path: PathBuf,
	#[serde(default)]
	pub(super) app_service_config_files: Vec<PathBuf>,
	#[serde(default)]
	pub(super) old_signing_keys: BTreeMap<String, OldSigningKey>,
	#[serde(default)]
	pub(super) password_config: PasswordConfig,
	#[serde(default)]
	pub(super) registration_requires_token: bool,
	#[serde(default)]
	pub(super) experimental_features: ExperimentalFeatures,
	pub(super) matrix_authentication_service: Option<Value>,
	#[serde(default)]
	oidc_providers: Vec<OidcProvider>,
	oidc_config: Option<OidcProvider>,
	server_notices: Option<ServerNotices>,
	/// Python plugins, and their legacy form for password checks.
	#[serde(default)]
	pub(super) modules: Vec<Module>,
	#[serde(default)]
	pub(super) password_providers: Vec<Module>,

	/// Every merged top-level key, for the audit and the translation.
	#[serde(skip)]
	pub(super) keys: Keys,

	/// Files and directory entries left out of the merge, and why.
	#[serde(skip)]
	pub(super) ignored: Vec<String>,

	/// The files merged, in order.
	#[serde(skip)]
	read: Vec<PathBuf>,
}

#[derive(Debug, Deserialize)]
pub(super) struct Module {
	#[serde(default)]
	pub(super) module: String,
}

#[derive(Debug, Deserialize)]
struct ServerNotices {
	system_mxid_localpart: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct OidcProvider {
	idp_id: Option<String>,
	enabled: Option<bool>,
	pub(super) issuer: String,
	pub(super) user_mapping_provider: Option<Value>,
}

fn default_media_store_path() -> PathBuf { "media_store".into() }

#[derive(Debug, Deserialize)]
pub(super) struct OldSigningKey {
	pub(super) key: String,
	pub(super) expired_ts: u64,
}

#[derive(Default, Deserialize)]
pub(super) struct PasswordConfig {
	pub(super) pepper: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct ExperimentalFeatures {
	pub(super) msc3861: Option<Value>,
	#[serde(default)]
	msc3866: Msc3866,
}

#[derive(Debug, Default, Deserialize)]
struct Msc3866 {
	#[serde(default)]
	enabled: bool,
	#[serde(default)]
	require_approval_for_new_accounts: bool,
}

impl SynapseConfig {
	/// Reads Synapse's `-c` paths (see `config/files.rs`). Relative paths in
	/// them are kept as they are, so they resolve against the importer's
	/// working directory, as Synapse resolved them against its own.
	pub(super) fn read(paths: &[PathBuf]) -> Result<Self> {
		Self::from_merged(files::read(paths)?)
			.map_err(|e| err!("Synapse config {paths:?}: {e}{}", conf_d_hint(paths)))
	}

	/// homeserver.yaml's contents, as read from `path`.
	#[cfg(any(feature = "fuzzing", test))]
	pub(super) fn parse(contents: &str, path: &std::path::Path) -> Result<Self> {
		let mut merged = files::Merged::default();
		files::merge(&mut merged, path, contents)?;
		files::resolve_workers(&mut merged)?;
		Self::from_merged(merged).map_err(|e| err!("Synapse config {path:?}: {e}"))
	}

	fn from_merged(merged: files::Merged) -> Result<Self> {
		let mut config: Self = serde_yaml::from_value(Value::Mapping(merged.keys.clone()))
			.map_err(|e| err!("{e}"))?;

		config.keys = Keys(merged.keys);
		config.ignored = merged.ignored;
		config.read = merged.read;
		Ok(config)
	}

	/// What Synapse's config means for this import (see `config/audit.rs`).
	pub(super) fn audit(&self, state_db_given: bool) -> Audit {
		let mut audit = audit::audit(&self.keys.0, state_db_given);
		audit
			.warnings
			.extend(self.ignored.iter().cloned());
		audit
			.warnings
			.extend(modes::warnings(&self.signing_key_path, &self.read));
		audit
	}

	/// A tuwunel config (see `config/translate.rs`), headed by the audit.
	pub(super) fn translate(&self) -> String {
		let audit = self.audit(false);
		let notes: Vec<String> = audit
			.refusals
			.into_iter()
			.map(|refusal| format!("the import refuses: {refusal}"))
			.chain(audit.warnings)
			.collect();

		translate::translate(&self.keys.0, &notes)
	}

	/// The OIDC provider Synapse records as `auth_provider` in
	/// user_external_ids: "oidc" for the legacy `oidc_config`, otherwise
	/// "oidc-" and its idp_id.
	pub(super) fn oidc_provider(&self, auth_provider: &str) -> Option<&OidcProvider> {
		// The legacy block is off unless enabled; list entries are on unless disabled.
		let legacy = self
			.oidc_config
			.iter()
			.filter(|provider| provider.enabled == Some(true));

		let listed = self
			.oidc_providers
			.iter()
			.filter(|provider| provider.enabled != Some(false));

		legacy
			.chain(listed)
			.find(|provider| match provider.idp_id.as_deref().unwrap_or("oidc") {
				| "oidc" => auth_provider == "oidc",
				| idp_id => auth_provider.strip_prefix("oidc-") == Some(idp_id),
			})
	}

	/// Synapse sends server notices only when `server_notices` names a user.
	pub(super) fn server_notices_localpart(&self) -> Option<&str> {
		self.server_notices
			.as_ref()?
			.system_mxid_localpart
			.as_deref()
	}

	/// Whether Synapse refuses logins of users whose `approved` is false: only
	/// with MSC3866 on (synapse/rest/client/login.py `_require_approval`).
	pub(super) fn requires_approval(&self) -> bool {
		let msc3866 = &self.experimental_features.msc3866;
		msc3866.enabled && msc3866.require_approval_for_new_accounts
	}

	/// Whether logins are delegated to the Matrix Authentication Service,
	/// whose tokens tuwunel cannot accept.
	pub(super) fn delegates_auth(&self) -> bool {
		let enabled = |value: &Value| {
			value
				.get("enabled")
				.and_then(Value::as_bool)
				.unwrap_or(false)
		};

		self.matrix_authentication_service
			.as_ref()
			.is_some_and(enabled)
			|| self
				.experimental_features
				.msc3861
				.as_ref()
				.is_some_and(enabled)
	}
}

/// Debug shows only the key names: values may be secrets.
#[derive(Default)]
pub(super) struct Keys(pub(super) Mapping);

impl fmt::Debug for Keys {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_list().entries(self.0.keys()).finish()
	}
}

/// The Debian package keeps server_name in conf.d/, which its systemd unit
/// passes as a second -c.
fn conf_d_hint(paths: &[PathBuf]) -> String {
	let [path] = paths else {
		return String::new();
	};

	path.parent()
		.map(|dir| dir.join("conf.d"))
		.filter(|conf_d| conf_d.is_dir())
		.map(|conf_d| {
			format!(
				" ({} exists: if Synapse runs with -c {} too, pass it as a second \
				 --import-synapse)",
				conf_d.display(),
				conf_d.display()
			)
		})
		.unwrap_or_default()
}

impl fmt::Debug for PasswordConfig {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("PasswordConfig")
			.field("pepper", &self.pepper.as_ref().map(|_| "<redacted>"))
			.finish()
	}
}

#[cfg(test)]
mod tests;
