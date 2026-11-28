//! Synapse's S3 storage provider as the `synapse_media` storage provider the
//! import reads offloaded media from (`media/held.rs`).

use serde_yaml::Value;

use super::{Out, string};

const S3_MODULE: &str = "s3_storage_provider.S3StorageProviderBackend";
const SECTION: &str = "global.storage_provider.synapse_media.s3";

/// synapse-s3-storage-provider's `config` keys and tuwunel's.
const KEYS: &[(&str, &str)] = &[
	("bucket", "bucket"),
	("region_name", "region"),
	("endpoint_url", "endpoint"),
	("access_key_id", "key"),
	("secret_access_key", "secret"),
	("session_token", "token"),
];

pub(super) fn translate(out: &mut Out<'_>) {
	let Some(providers) = out
		.take("media_storage_providers")
		.and_then(Value::as_sequence)
	else {
		return;
	};

	for other in providers
		.iter()
		.filter_map(|p| p.get("module").and_then(Value::as_str))
		.filter(|module| *module != S3_MODULE)
	{
		out.note(
			"global",
			format!(
				"media_storage_providers: {other} not translated; copy its media into \
				 media_store_path before the import"
			),
		);
	}

	let s3: Vec<&Value> = providers
		.iter()
		.filter(|p| p.get("module").and_then(Value::as_str) == Some(S3_MODULE))
		.collect();

	let [provider] = s3.as_slice() else {
		if s3.len() > 1 {
			out.note(
				"global",
				"media_storage_providers: only one S3 provider translates; copy the others' \
				 media into media_store_path before the import",
			);
		}
		return;
	};

	let config = provider.get("config");
	let field = |key: &str| config.and_then(|c| c.get(key)).and_then(string);
	out.note(
		SECTION,
		"Synapse's S3 provider: the import reads media missing from media_store_path here. It \
		 is not in media_storage_providers, so tuwunel stores nothing in it; drop it after the \
		 import",
	);

	for (synapse, ours) in KEYS {
		if let Some(value) = field(synapse) {
			out.set(SECTION, ours, value);
		}
	}

	if field("endpoint_url").is_some_and(|url| url.starts_with("http://")) {
		out.set(SECTION, "use_https", false);
	}

	if let Some(prefix) = field("prefix").filter(|prefix| !prefix.is_empty()) {
		if !prefix.ends_with('/') {
			out.note(
				SECTION,
				format!(
					"prefix {prefix:?} has no trailing /: Synapse glued it to each key, \
					 tuwunel's base_path adds a /, so the keys won't match; move the objects or \
					 fix the prefix by hand"
				),
			);
		}

		out.set(SECTION, "base_path", prefix.trim_end_matches('/'));
	}
}
