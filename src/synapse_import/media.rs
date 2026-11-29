//! Media uploaded to this server, under the MXC URIs rooms and profiles already
//! point at. Thumbnails are left behind: tuwunel generates them again on
//! demand. Remote media is in `remote_media`. Quarantined files are skipped:
//! tuwunel can't block a file, so serving it would undo the quarantine.

mod copied;
mod flags;
mod held;

use std::{
	collections::HashSet,
	path::{Path, PathBuf},
	pin::pin,
};

use futures::{Stream, StreamExt, TryStreamExt};
use ruma::{Mxc, UserId};
use tuwunel_core::{
	Err, Error, Result, err, utils::content_disposition::make_content_disposition,
};
use tuwunel_service::{Services, media::file_parts};

pub(super) use self::{
	copied::Copied,
	held::{Held, SYNAPSE_MEDIA, locate, read},
};
use super::{
	Report, failpoint, presync,
	source::{Source, user_id},
};
use crate::source::Row;

pub(super) async fn import(
	services: &Services,
	source: &Source,
	media_store: &Path,
	dry_run: bool,
	report: &mut Report,
) -> Result {
	let mut rows = pin!(
		source
			.stream(
				"SELECT media_id, media_type, upload_name, user_id, quarantined_by IS NOT NULL \
				 FROM local_media_repository WHERE url_cache IS NULL ORDER BY created_ts",
				&[],
			)
			.await?
	);

	let mut copied = Copied::start(report, dry_run);
	let presynced = !dry_run && presync::happened(services);
	let mut listed = HashSet::new();
	while let Some(row) = rows.try_next().await? {
		let Some(media_id) = row.get::<_, Option<&str>>(0) else {
			report.skip("media without a media ID".to_owned());
			continue;
		};

		if presynced {
			listed.insert(media_id.to_owned());
		}

		match import_media(services, media_store, &mut copied, media_id, &row).await {
			| Ok(()) => {
				Report::count(&mut report.media);
				failpoint::reached("media", report.media).await;
			},
			| Err(e) => report.skip(format!("media {media_id}: {e}")),
		}
	}

	if presynced {
		presync::remove_unlisted(services, &listed, report).await?;
	}

	copied.finish(report);
	flags::report(services, source, report).await
}

async fn import_media(
	services: &Services,
	media_store: &Path,
	copied: &mut Copied,
	media_id: &str,
	row: &Row,
) -> Result {
	let mxc = Mxc {
		server_name: services.globals.server_name(),
		media_id,
	};

	if row.get::<_, bool>(4) {
		if !copied.dry_run {
			presync::remove_quarantined(services, &mxc).await?;
		}

		return Err!("quarantined in Synapse, which tuwunel has no equivalent for");
	}

	let user_id = row
		.get::<_, Option<&str>>(3)
		.map(|_| user_id(row, 3))
		.transpose()?;

	let file = File {
		media_store,
		path: local_content_path(media_store, media_id)?,
		content_type: row.get(1),
		filename: row.get(2),
	};

	store(services, &mxc, user_id.as_deref(), &file, copied).await
}

/// A file in Synapse's media store (`media_store`, the root `path` is under)
/// and what it was served as.
pub(super) struct File<'a> {
	pub(super) media_store: &'a Path,
	pub(super) path: PathBuf,
	pub(super) content_type: Option<&'a str>,
	pub(super) filename: Option<&'a str>,
}

/// Stores `file` as `mxc`, from the media store or else Synapse's storage
/// provider (see `media/held.rs`). In a dry run, only checks the file can be
/// read (see [`Copied`]): the media store may be remote, and a rehearsal
/// mustn't fill it.
pub(super) async fn store(
	services: &Services,
	mxc: &Mxc<'_>,
	user_id: Option<&UserId>,
	file: &File<'_>,
	copied: &mut Copied,
) -> Result {
	let cannot_read = |e: Error| err!("cannot read its file: {e}");

	let held = locate(services, file.media_store, &file.path)
		.await
		.map_err(cannot_read)?;

	let Some(held) = held else {
		return Err!("cannot read its file: not in media_store_path{}", provider_hint(services));
	};

	if copied.dry_run {
		return match held {
			| Held::Local { .. } => copied
				.check(&file.path)
				.await
				.map_err(cannot_read),
			| Held::Provider { length, .. } => {
				copied.bytes = copied.bytes.saturating_add(length);
				Ok(())
			},
		};
	}

	// A pre-sync's or an interrupted run's copy; a shorter one was cut off mid-write.
	let stored = services.media.media_entry(mxc).await;
	if stored.is_some_and(|entry| entry.media_length == Some(held.length())) {
		return Ok(());
	}

	let content_disposition = make_content_disposition(None, file.content_type, file.filename);
	let disposition = Some(&content_disposition);
	let length = match &held {
		| Held::Local { .. } =>
			services
				.media
				.create_from_file(
					mxc,
					user_id,
					disposition,
					file.content_type,
					&file.path,
					|| parked(file_parts(file.path.clone())),
				)
				.await?,
		| Held::Provider { key, length } => {
			let provider = held::provider(services).expect("located through it");
			let bytes = provider.get(key).await.map_err(cannot_read)?;
			services
				.media
				.create(mxc, user_id, disposition, file.content_type, &bytes)
				.await?;
			*length
		},
	};

	copied.bytes = copied.bytes.saturating_add(length);
	Ok(())
}

/// A file's parts, with the failpoint `media_part` before each one past the
/// first: a kill there stops a multipart copy midway.
fn parked<S>(parts: S) -> impl Stream<Item = S::Item> + Send
where
	S: Stream + Send,
	S::Item: Send,
{
	parts.enumerate().then(async |(index, part)| {
		if index > 0 {
			failpoint::reached("media_part", index.saturating_add(1)).await;
		}

		part
	})
}

fn provider_hint(services: &Services) -> &'static str {
	match held::provider(services) {
		| Some(_) => " nor in the synapse_media storage provider",
		| None => "",
	}
}

pub(super) fn local_content_path(media_store: &Path, media_id: &str) -> Result<PathBuf> {
	content_path(&media_store.join("local_content"), media_id)
}

/// Synapse's layout: `<dir>/ab/cd/efgh…` for file ID `abcdefgh…`. Only the
/// characters Synapse generates are accepted, so the ID can't leave `dir`.
pub(super) fn content_path(dir: &Path, media_id: &str) -> Result<PathBuf> {
	if !media_id
		.chars()
		.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
	{
		return Err!("media ID isn't a plain name");
	}

	let rest = media_id.get(4..).filter(|rest| !rest.is_empty());
	let (Some(first), Some(second), Some(rest)) = (media_id.get(..2), media_id.get(2..4), rest)
	else {
		return Err!("media ID is too short for Synapse's media store layout");
	};

	Ok(dir.join(first).join(second).join(rest))
}

#[cfg(test)]
mod tests {
	use std::path::Path;

	use super::local_content_path;

	#[test]
	fn local_content_path_splits_the_id() {
		let path = local_content_path(Path::new("/media"), "abcdefgh").expect("a plain ID");

		assert_eq!(path, Path::new("/media/local_content/ab/cd/efgh"));
	}

	#[test]
	fn local_content_path_refuses_short_ids() {
		local_content_path(Path::new("/media"), "abcd").unwrap_err();
		local_content_path(Path::new("/media"), "").unwrap_err();
	}

	#[test]
	fn local_content_path_refuses_traversal() {
		for media_id in ["../../etc/passwd", "ab/cdefgh", "ab\\cdefgh", "abcd..", "ab:cdefgh"] {
			assert!(local_content_path(Path::new("/media"), media_id).is_err(), "{media_id}");
		}
	}

	#[test]
	fn local_content_path_refuses_non_ascii_ids() {
		local_content_path(Path::new("/media"), "abcdéfgh").unwrap_err();
		local_content_path(Path::new("/media"), "ééééé").unwrap_err();
	}
}
