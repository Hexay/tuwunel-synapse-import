//! Where a Synapse media file is: under `media_store_path`, or only in the
//! storage provider Synapse moved it to (synapse-s3-storage-provider), which
//! tuwunel reads as its own storage provider named [`SYNAPSE_MEDIA`]. That
//! provider keeps Synapse's layout: the key is the path below the media store.

use std::{io::ErrorKind, path::Path, sync::Arc};

use tuwunel_core::{Err, Error, Result};
use tuwunel_service::{Services, storage::Provider};

/// The tuwunel storage provider the import reads Synapse's offloaded media
/// from; `--translate-synapse-config` writes it from Synapse's S3 provider.
pub(in super::super) const SYNAPSE_MEDIA: &str = "synapse_media";

pub(in super::super) enum Held {
	Local {
		length: u64,
	},
	Provider {
		key: String,
		length: u64,
	},
}

impl Held {
	pub(in super::super) fn length(&self) -> u64 {
		match self {
			| Self::Local { length } | Self::Provider { length, .. } => *length,
		}
	}
}

pub(in super::super) fn provider(services: &Services) -> Option<&Arc<Provider>> {
	services.storage.provider(SYNAPSE_MEDIA).ok()
}

/// `None` when neither has the file.
pub(in super::super) async fn locate(
	services: &Services,
	media_store: &Path,
	path: &Path,
) -> Result<Option<Held>> {
	match tokio::fs::metadata(path).await {
		| Ok(meta) => return Ok(Some(Held::Local { length: meta.len() })),
		| Err(e) if e.kind() != ErrorKind::NotFound => return Err(e.into()),
		| Err(_) => {},
	}

	let Some(provider) = provider(services) else {
		return Ok(None);
	};

	let key = key(media_store, path)?;
	match provider.head(&key).await {
		| Ok(meta) => Ok(Some(Held::Provider { key, length: meta.size })),
		| Err(Error::ObjectStore(object_store::Error::NotFound { .. })) => Ok(None),
		| Err(e) => Err(e),
	}
}

/// The path below the media store, `/`-separated, as the provider stores it.
fn key(media_store: &Path, path: &Path) -> Result<String> {
	let Ok(relative) = path.strip_prefix(media_store) else {
		return Err!("{} is outside the media store", path.display());
	};

	let parts: Option<Vec<&str>> = relative
		.components()
		.map(|part| part.as_os_str().to_str())
		.collect();

	match parts {
		| Some(parts) => Ok(parts.join("/")),
		| None => Err!("{} is not a UTF-8 path", path.display()),
	}
}

#[cfg(test)]
mod tests {
	use std::path::Path;

	use super::key;

	#[test]
	fn keys_are_the_path_below_the_store() {
		let store = Path::new("/data/media_store");
		let path = store.join("local_content/ab/cd/efgh");
		assert_eq!(key(store, &path).expect("below"), "local_content/ab/cd/efgh");
		key(store, Path::new("/elsewhere/x")).unwrap_err();
	}
}
