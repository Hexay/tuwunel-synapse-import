//! Media uploaded to this server, under the MXC URIs rooms and profiles already
//! point at. Thumbnails are left behind: tuwunel generates them again on
//! demand. Remote media is in `remote_media`. Quarantined files are skipped:
//! tuwunel can't block a file, so serving it would undo the quarantine.

mod flags;

use std::{
	collections::HashSet,
	path::{Path, PathBuf},
	pin::pin,
	time::{Duration, Instant},
};

use futures::TryStreamExt;
use ruma::{Mxc, UserId};
use tuwunel_core::{
	Err, Error, Result, err, utils::content_disposition::make_content_disposition,
};
use tuwunel_service::{Services, media::file_parts};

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
		path: local_content_path(media_store, media_id)?,
		content_type: row.get(1),
		filename: row.get(2),
	};

	store(services, &mxc, user_id.as_deref(), &file, copied).await
}

/// The media bytes the import copies, and in a dry run how fast a sample of
/// them read: the dry run doesn't copy, so its own duration leaves the copy
/// out of the downtime it measures.
#[derive(Debug, Default)]
pub(super) struct Copied {
	dry_run: bool,
	bytes: u64,
	sampled: u64,
	spent: Duration,
}

/// Read in full per dry run, for the throughput estimate.
const SAMPLE_BYTES: u64 = 256 * 1024 * 1024;

impl Copied {
	/// Carries on from the media phase before, if any.
	pub(super) fn start(report: &mut Report, dry_run: bool) -> Self {
		Self {
			dry_run,
			..std::mem::take(&mut report.media_copied)
		}
	}

	pub(super) fn dry_run(&self) -> bool { self.dry_run }

	pub(super) fn finish(self, report: &mut Report) {
		report.media_bytes = self.bytes;
		report.media_copy_estimate_secs = self.estimate().filter(|_| self.dry_run);

		report.media_copied = self;
	}

	fn estimate(&self) -> Option<u64> {
		let per_byte = self.spent.as_secs_f64() / u64_f64(self.sampled.max(1));
		(self.sampled > 0).then(|| f64_secs(per_byte * u64_f64(self.bytes)))
	}

	async fn check(&mut self, path: &Path) -> Result {
		let length = tokio::fs::metadata(path).await?.len();
		if self.sampled < SAMPLE_BYTES {
			let started = Instant::now();
			let mut parts = pin!(file_parts(path.to_owned()));
			while self.sampled < SAMPLE_BYTES
				&& let Some(part) = parts.try_next().await?
			{
				self.sampled = self.sampled.saturating_add(len(&part));
			}
			self.spent = self.spent.saturating_add(started.elapsed());
		} else {
			tokio::fs::File::open(path).await.map(drop)?;
		}

		self.bytes = self.bytes.saturating_add(length);
		Ok(())
	}
}

fn len(bytes: &[u8]) -> u64 { u64::try_from(bytes.len()).unwrap_or(u64::MAX) }

#[expect(
	clippy::cast_precision_loss,
	clippy::as_conversions,
	reason = "an estimate"
)]
fn u64_f64(n: u64) -> f64 { n as f64 }

#[expect(
	clippy::cast_possible_truncation,
	clippy::cast_sign_loss,
	clippy::as_conversions,
	reason = "an estimate"
)]
fn f64_secs(secs: f64) -> u64 { secs.ceil() as u64 }

/// A file in Synapse's media store and what it was served as.
pub(super) struct File<'a> {
	pub(super) path: PathBuf,
	pub(super) content_type: Option<&'a str>,
	pub(super) filename: Option<&'a str>,
}

/// Stores `file` as `mxc`. In a dry run, only checks the file can be read
/// (see [`Copied`]): the media store may be remote, and a rehearsal mustn't
/// fill it.
pub(super) async fn store(
	services: &Services,
	mxc: &Mxc<'_>,
	user_id: Option<&UserId>,
	file: &File<'_>,
	copied: &mut Copied,
) -> Result {
	let cannot_read = |e: Error| err!("cannot read its file: {e}");

	if copied.dry_run {
		return copied
			.check(&file.path)
			.await
			.map_err(cannot_read);
	}

	let length = tokio::fs::metadata(&file.path)
		.await
		.map_err(|e| cannot_read(e.into()))?
		.len();

	// A pre-sync's or an interrupted run's copy; a shorter one was cut off mid-write.
	let stored = services.media.media_entry(mxc).await;
	if stored.is_some_and(|entry| entry.media_length == Some(length)) {
		return Ok(());
	}

	let content_disposition = make_content_disposition(None, file.content_type, file.filename);
	let length = services
		.media
		.create_from_file(mxc, user_id, Some(&content_disposition), file.content_type, &file.path)
		.await?;

	copied.bytes = copied.bytes.saturating_add(length);
	Ok(())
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
