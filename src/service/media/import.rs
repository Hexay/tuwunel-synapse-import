//! Media stored from and compared against files on disk in bounded parts, so
//! an importer copying a multi-gigabyte upload holds one part, not the file.

use std::path::{Path, PathBuf};

use bytes::{Bytes, BytesMut};
use futures::{Stream, StreamExt, TryStreamExt, stream};
use ruma::{Mxc, UserId, http_headers::ContentDisposition};
use tokio::{fs::File, io::AsyncReadExt};
use tuwunel_core::{Err, Error, Result, err, implement, utils::stream::IterStream};

use super::{Dim, Service, thumbnail::sequence};

/// Read and upload size; S3 needs parts of at least 5 MiB but the last.
pub const PART_BYTES: usize = 8 * 1024 * 1024;

/// Stores the file at `path` as `mxc`, like [`Service::create`] but reading it
/// one part at a time, and returns its length.
#[implement(Service)]
pub async fn create_from_file(
	&self,
	mxc: &Mxc<'_>,
	user: Option<&UserId>,
	content_disposition: Option<&ContentDisposition>,
	content_type: Option<&str>,
	path: &Path,
) -> Result<u64> {
	let length = tokio::fs::metadata(path).await?.len();
	let head = file_parts(path.to_owned())
		.boxed()
		.try_next()
		.await?
		.unwrap_or_default();

	// A picture whose walk outlasts the first part is stored as declared, as a truncated one is.
	let walk = sequence(&head);
	let key = self.db.create_file_metadata(
		mxc,
		user,
		&Dim::default(),
		content_disposition,
		walk.stored_type(content_type),
	)?;

	let name = self.get_media_name_sha256(&key);
	// Below one part, a single put; above, multipart, which the local store stages and renames.
	let size = usize::try_from(length)
		.ok()
		.filter(|&length| length <= PART_BYTES);

	let mut uploads: usize = 0;
	for provider in self.upload_providers() {
		provider
			.put(&name, size, file_parts(path.to_owned()))
			.await
			.map_err(|e| err!(Database("Failed to store media on {}: {e}", provider.name)))?;
		uploads = uploads.saturating_add(1);
	}

	if uploads == 0 {
		return Err!(Database("No storage provider takes new media."));
	}

	Ok(length)
}

/// Feeds the stored bytes of `mxc`, from the first provider that has them, to
/// `part` in the provider's own chunks.
#[implement(Service)]
pub async fn read_stored<F>(&self, mxc: &Mxc<'_>, mut part: F) -> Result
where
	F: FnMut(&[u8]) + Send,
{
	let Some(metadata) = self.get_metadata(mxc).await else {
		return Err!(Request(NotFound("Media not found.")));
	};

	let name = self.get_media_name_sha256(&metadata.key);
	let provider = self
		.storage_providers()
		.stream()
		.filter_map(async |provider| provider.head(&name).await.ok().map(|_| provider))
		.boxed()
		.next()
		.await;

	let Some(provider) = provider else {
		return Err!(Request(NotFound("Media not found.")));
	};

	provider
		.fetch(&name)
		.try_for_each(|(bytes, _)| {
			part(&bytes);
			futures::future::ok(())
		})
		.await
}

/// The file at `path` in parts of [`PART_BYTES`], the last one shorter.
pub fn file_parts(path: PathBuf) -> impl Stream<Item = Result<Bytes>> + Send {
	stream::try_unfold(None::<File>, move |file| {
		let path = path.clone();
		async move {
			let mut file = match file {
				| Some(file) => file,
				| None => File::open(&path).await?,
			};

			let mut part = BytesMut::with_capacity(PART_BYTES);
			while part.len() < PART_BYTES {
				if file.read_buf(&mut part).await? == 0 {
					break;
				}
			}

			Ok::<_, Error>((!part.is_empty()).then(|| (part.freeze(), Some(file))))
		}
	})
}

#[cfg(test)]
mod tests {
	use futures::TryStreamExt;

	use super::{PART_BYTES, file_parts};

	#[tokio::test]
	async fn file_parts_are_whole_parts_then_the_rest() {
		let path =
			std::env::temp_dir().join(format!("tuwunel-file-parts-{}", std::process::id()));
		let bytes: Vec<u8> = (0..PART_BYTES * 2 + 12_345)
			.map(|i| u8::try_from(i % 251).expect("below 251"))
			.collect();
		tokio::fs::write(&path, &bytes)
			.await
			.expect("a temp file");

		let parts: Vec<_> = file_parts(path.clone())
			.try_collect()
			.await
			.expect("readable");
		_ = tokio::fs::remove_file(&path).await;

		let sizes: Vec<usize> = parts.iter().map(bytes::Bytes::len).collect();
		assert_eq!(sizes, [PART_BYTES, PART_BYTES, 12_345], "two full parts, then the rest");
		assert_eq!(parts.concat(), bytes, "the parts are the file");
	}

	#[tokio::test]
	async fn file_parts_of_an_empty_file_is_nothing() {
		let path =
			std::env::temp_dir().join(format!("tuwunel-file-empty-{}", std::process::id()));
		tokio::fs::write(&path, b"")
			.await
			.expect("a temp file");

		let parts: Vec<_> = file_parts(path.clone())
			.try_collect()
			.await
			.expect("readable");
		_ = tokio::fs::remove_file(&path).await;

		assert!(parts.is_empty(), "no part for no bytes");
	}
}
