//! Access tokens: each imported device's must still name it.

use tuwunel_core::Result;
use tuwunel_service::users::device::TOKEN_LENGTH;

use super::{
	super::{
		Report, mas,
		sessions::{Tokens, latest_tokens},
	},
	Ctx,
};

/// Tokens never appear in the findings.
pub(super) async fn verify(ctx: &mut Ctx<'_>) -> Result {
	let services = ctx.services;
	let mut scratch = Report::default();
	let tokens: Tokens = match ctx.mas {
		| Some(mas) => mas::sessions::tokens(mas, services, &mut scratch).await?,
		| None => latest_tokens(ctx.source, &mut scratch).await?,
	};

	let mut tokens: Vec<_> = tokens.into_iter().collect();
	tokens.sort_by(|a, b| a.0.cmp(&b.0));
	for ((user_id, device_id), token) in tokens {
		if !ctx.active.contains(&user_id) {
			continue;
		}

		let subject = format!("{user_id} {device_id}");
		if !ctx.has_device(&user_id, &device_id) {
			ctx.out
				.excuse("tokens", subject, "no such device in Synapse");
			continue;
		}

		if token.token.len() < TOKEN_LENGTH {
			ctx.out
				.excuse("tokens", subject, "too short to keep");
			continue;
		}

		match services.users.find_from_token(&token.token).await {
			| Ok((user, device, _)) if user == user_id && device == device_id =>
				ctx.out.matched("tokens"),
			| Ok((user, device, _)) =>
				ctx.out
					.differs("tokens", subject, format!("names {user} {device}")),
			| Err(_) => ctx
				.out
				.missing("tokens", subject, "the access token isn't known"),
		}
	}

	Ok(())
}
