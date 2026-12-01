//! `media_storage_providers`: Synapse may have deleted the local copies of
//! media it moved to the provider. The import goes ahead only if every local
//! media file is still under `media_store_path`, or tuwunel has the
//! `synapse_media` storage provider to read the rest from (`media/held.rs`).

use tuwunel_core::Result;
use tuwunel_service::Services;

use super::super::{
	config::SynapseConfig,
	media::{Held, SYNAPSE_MEDIA, local_content_path, locate},
	source::Source,
};

const SAMPLES: usize = 3;

/// What the media store and the provider hold of Synapse's local media.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Found {
	pub(super) total: usize,
	pub(super) missing: Vec<String>,
	pub(super) reader: bool,
	/// Files the provider holds that the store doesn't.
	pub(super) in_provider: usize,
}

pub(super) async fn check(
	services: &Services,
	config: &SynapseConfig,
	source: &Source,
	providers: Option<&str>,
) -> Result<Option<Result<String, String>>> {
	let Some(providers) = providers else {
		return Ok(None);
	};

	let store = &config.media_store_path;
	let rows = source
		.rows(
			"SELECT media_id FROM local_media_repository WHERE url_cache IS NULL AND \
			 quarantined_by IS NULL",
			&[],
		)
		.await?;

	let mut found = Found {
		reader: services.storage.provider(SYNAPSE_MEDIA).is_ok(),
		..Found::default()
	};

	for media_id in rows
		.iter()
		.filter_map(|row| row.get::<_, Option<&str>>(0))
	{
		let Ok(path) = local_content_path(store, media_id) else {
			continue;
		};

		found.total = found.total.saturating_add(1);
		match locate(services, store, &path).await? {
			| None => found.missing.push(media_id.to_owned()),
			| Some(Held::Provider { .. }) =>
				found.in_provider = found.in_provider.saturating_add(1),
			| Some(Held::Local { .. }) => {},
		}
	}

	Ok(Some(verdict(providers, &found)))
}

/// `Ok` a warning, `Err` a refusal.
pub(super) fn verdict(providers: &str, found: &Found) -> Result<String, String> {
	let missing = found.missing.len();
	let samples = found
		.missing
		.iter()
		.take(SAMPLES)
		.map(String::as_str)
		.collect::<Vec<_>>()
		.join(", ");

	// A provider that holds none of the store's missing files is almost surely
	// misconfigured (bucket, base_path, endpoint, addressing): skipping them all
	// would import no media from it without a word beyond this check.
	if missing > 0 && found.reader && found.in_provider == 0 {
		return Err(format!(
			"media_storage_providers is set ({providers}) and {missing} of {} local media files \
			 are not under media_store_path (e.g. {samples}), but the {SYNAPSE_MEDIA} storage \
			 provider holds none of them: check its bucket, base_path, endpoint and \
			 use_vhost_request against Synapse's S3 provider. If they are lost, remove \
			 {SYNAPSE_MEDIA} and pass media_storage_providers: [] in a last config file",
			found.total
		));
	}

	match (missing, found.reader) {
		| (0, true) => Ok(format!(
			"media_storage_providers is set ({providers}): all {} local media files are under \
			 media_store_path or in the {SYNAPSE_MEDIA} storage provider",
			found.total
		)),
		| (0, false) => Ok(format!(
			"media_storage_providers is set ({providers}), but all {} local media files are \
			 still under media_store_path: they are imported from there",
			found.total
		)),
		| (_, true) => Ok(format!(
			"media_storage_providers is set ({providers}): {missing} of {} local media files \
			 are neither under media_store_path nor in the {SYNAPSE_MEDIA} storage provider \
			 (e.g. {samples}); they are skipped",
			found.total
		)),
		| (_, false) => Err(format!(
			"media_storage_providers is set ({providers}) and {missing} of {} local media files \
			 are not under media_store_path (e.g. {samples}): Synapse moved them to the \
			 provider. Give tuwunel a storage provider named {SYNAPSE_MEDIA} for Synapse's \
			 bucket (--translate-synapse-config writes it from Synapse's S3 provider) and the \
			 import reads them from there, or copy them back first (aws s3 sync \
			 s3://<bucket>/<prefix> <media_store_path>)",
			found.total
		)),
	}
}

#[cfg(test)]
mod tests {
	use super::{Found, verdict};

	#[test]
	fn missing_media_is_refused_only_without_a_reader() {
		let found = |missing: &[&str], reader| Found {
			total: 5,
			missing: missing.iter().map(|&id| id.to_owned()).collect(),
			reader,
			in_provider: 1,
		};

		let empty = Found {
			in_provider: 0,
			..found(&["a", "b"], true)
		};
		let refusal = verdict("s3", &empty).unwrap_err();
		assert!(refusal.contains("provider holds none of them"), "{refusal}");

		let refusal = verdict("s3", &found(&["a", "b", "c", "d"], false)).unwrap_err();
		assert!(refusal.contains("4 of 5 local media files are not under"), "{refusal}");
		assert!(refusal.contains("(e.g. a, b, c)"), "{refusal}");
		assert!(refusal.contains("synapse_media"), "{refusal}");

		let skipped = verdict("s3", &found(&["a"], true)).expect("a warning");
		assert!(skipped.contains("1 of 5 local media files are neither"), "{skipped}");
		assert!(
			verdict("s3", &found(&[], false))
				.expect("a warning")
				.contains("still under")
		);
		assert!(
			verdict("s3", &found(&[], true))
				.expect("a warning")
				.contains("all 5")
		);
	}
}
