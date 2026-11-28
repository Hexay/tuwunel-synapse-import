use std::{
	path::Path,
	pin::pin,
	time::{Duration, Instant},
};

use futures::TryStreamExt;
use tuwunel_core::Result;
use tuwunel_service::media::file_parts;

use super::super::Report;

/// The media bytes the import copies, and in a dry run how fast a sample of
/// them read: the dry run doesn't copy, so its own duration leaves the copy
/// out of the downtime it measures.
#[derive(Debug, Default)]
pub(in super::super) struct Copied {
	pub(super) dry_run: bool,
	pub(super) bytes: u64,
	sampled: u64,
	spent: Duration,
}

/// Read in full per dry run, for the throughput estimate.
const SAMPLE_BYTES: u64 = 256 * 1024 * 1024;

impl Copied {
	/// Carries on from the media phase before, if any.
	pub(in super::super) fn start(report: &mut Report, dry_run: bool) -> Self {
		Self {
			dry_run,
			..std::mem::take(&mut report.media_copied)
		}
	}

	pub(in super::super) fn dry_run(&self) -> bool { self.dry_run }

	pub(in super::super) fn finish(self, report: &mut Report) {
		report.media_bytes = self.bytes;
		report.media_copy_estimate_secs = self.estimate().filter(|_| self.dry_run);

		report.media_copied = self;
	}

	fn estimate(&self) -> Option<u64> {
		let per_byte = self.spent.as_secs_f64() / u64_f64(self.sampled.max(1));
		(self.sampled > 0).then(|| f64_secs(per_byte * u64_f64(self.bytes)))
	}

	pub(super) async fn check(&mut self, path: &Path) -> Result {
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
