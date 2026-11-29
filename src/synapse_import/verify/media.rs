//! Local media: each upload's metadata, and for a sample, the bytes. Synapse's
//! file is wherever the import found it: the media store or the synapse_media
//! storage provider (see `media/held.rs`).

use std::pin::pin;

use futures::TryStreamExt;
use md5::{Digest, Md5};
use ruma::Mxc;
use tuwunel_core::{Result, err};

use super::{
	super::media::{Held, local_content_path, locate, read},
	Ctx,
};

const DOMAIN: &str = "media";

pub(super) async fn verify(ctx: &mut Ctx<'_>) -> Result {
	let services = ctx.services;
	let media_store = &ctx.config.media_store_path;
	let mut rows = pin!(
		ctx.source
			.stream(
				"SELECT media_id, media_type, quarantined_by IS NOT NULL FROM \
				 local_media_repository WHERE url_cache IS NULL ORDER BY md5(media_id || $1)",
				&[&ctx.options.seed],
			)
			.await?
	);

	let mut compared: usize = 0;
	while let Some(row) = rows.try_next().await? {
		let Some(media_id) = row.get::<_, Option<&str>>(0) else {
			ctx.out.excuse(DOMAIN, "<none>", "no media ID");
			continue;
		};

		if row.get::<_, bool>(2) {
			ctx.out.excuse(DOMAIN, media_id, "quarantined");
			continue;
		}

		let path = match local_content_path(media_store, media_id) {
			| Ok(path) => path,
			| Err(e) => {
				ctx.out.excuse(DOMAIN, media_id, e);
				continue;
			},
		};

		let mxc = Mxc {
			server_name: services.globals.server_name(),
			media_id,
		};
		let Some(metadata) = services.media.get_metadata(&mxc).await else {
			match absent(&locate(services, media_store, &path).await) {
				| Some(detail) => ctx.out.missing(DOMAIN, media_id, detail),
				| None => ctx
					.out
					.excuse(DOMAIN, media_id, "Synapse's file is gone"),
			}
			continue;
		};

		let content_type: Option<&str> = row.get(1);
		if metadata.content_type.as_deref() != content_type {
			ctx.out.differs(
				DOMAIN,
				media_id,
				format!(
					"content type: Synapse {content_type:?}, tuwunel {:?}",
					metadata.content_type
				),
			);
			continue;
		}

		let sample = ctx.options.sample;
		if sample == 0 || compared < sample {
			compared = compared.saturating_add(1);
			let synapse = match locate(services, media_store, &path).await {
				| Ok(Some(held)) => {
					let mut hashed = Hashed::default();
					read(services, &held, &path, |part| hashed.update(part))
						.await
						.map(|()| hashed.finish())
				},
				| Ok(None) => Err(err!("in neither the media store nor synapse_media")),
				| Err(e) => Err(e),
			};
			let mut stored = Hashed::default();
			let tuwunel = services
				.media
				.read_stored(&mxc, |part| stored.update(part))
				.await
				.map(|()| stored.finish());
			match (synapse, tuwunel) {
				| (Ok(synapse), Ok(tuwunel)) if synapse == tuwunel => {},
				| (Err(e), _) => {
					ctx.out
						.excuse(DOMAIN, media_id, format!("can't read Synapse's file: {e}"));
					continue;
				},
				| _ => {
					ctx.out
						.differs(DOMAIN, media_id, "different bytes");
					continue;
				},
			}
		}

		ctx.out.matched(DOMAIN);
	}

	Ok(())
}

/// For an upload tuwunel has no media for: why it's missing, or `None` when
/// Synapse has no file for it anywhere either. A file that can't be looked up
/// counts as missing: nothing shows it was left behind on purpose.
fn absent(held: &Result<Option<Held>>) -> Option<String> {
	match held {
		| Ok(Some(_)) => Some("no such media".to_owned()),
		| Ok(None) => None,
		| Err(e) => Some(format!("no such media, and Synapse's file can't be looked up: {e}")),
	}
}

/// Length and MD5 of a file read in parts, so a large one is never held whole.
#[derive(Default)]
struct Hashed {
	length: usize,
	md5: Md5,
}

impl Hashed {
	fn update(&mut self, part: &[u8]) {
		self.length = self.length.saturating_add(part.len());
		self.md5.update(part);
	}

	fn finish(self) -> (usize, Vec<u8>) { (self.length, self.md5.finalize().to_vec()) }
}

#[cfg(test)]
mod tests {
	use super::{Held, absent, err};

	#[test]
	fn an_upload_synapse_still_holds_anywhere_is_missing() {
		let provider = Held::Provider {
			key: "local_content/ab/cd/ef".into(),
			length: 3,
		};
		assert!(absent(&Ok(Some(provider))).is_some(), "only in the provider");
		assert!(absent(&Ok(Some(Held::Local { length: 3 }))).is_some(), "on disk");
		assert!(absent(&Err(err!("throttled"))).is_some(), "lookup failed");
		assert!(absent(&Ok(None)).is_none(), "in no store: excused");
	}
}
