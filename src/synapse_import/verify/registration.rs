//! Registration tokens still usable on Synapse: each is usable on tuwunel
//! with the same uses so far and the same limits. Tokens only tuwunel holds
//! aren't looked for: its one listing deletes expired tokens as it goes.

use tuwunel_core::Result;
use tuwunel_service::registration_tokens::{DatabaseTokenInfo, TokenExpires, TokenInfo};

use super::{
	super::admin::{token_limits, usable_tokens},
	Ctx,
};

const DOMAIN: &str = "registration_tokens";

pub(super) async fn verify(ctx: &mut Ctx<'_>) -> Result {
	for row in usable_tokens(ctx.source).await? {
		let (completed, uses_allowed, expiry): (i32, Option<i32>, Option<i64>) =
			(row.get(2), row.get(1), row.get(3));
		// The token itself stays out of the findings.
		let subject = format!(
			"a token used {completed} of {uses_allowed:?} times, expiring at {expiry:?} ms"
		);
		if !ctx.config.registration_requires_token {
			ctx.out.excuse(
				DOMAIN,
				subject,
				"Synapse didn't require one to register, so none is imported",
			);
			continue;
		}

		let want = match token_limits(completed, uses_allowed, expiry) {
			| Ok(want) => want,
			| Err(e) => {
				ctx.out.excuse(DOMAIN, subject, e);
				continue;
			},
		};

		let token: &str = row.get(0);
		match ctx
			.services
			.registration_tokens
			.get_token_info(token)
			.await
		{
			| Ok(TokenInfo::Config) =>
				ctx.out
					.excuse(DOMAIN, subject, "tuwunel's config sets the same token"),
			| Ok(TokenInfo::Database(have)) => match differs(want, &have) {
				| None => ctx.out.matched(DOMAIN),
				| Some(detail) => ctx.out.differs(DOMAIN, subject, detail),
			},
			| Err(_) => ctx
				.out
				.missing(DOMAIN, subject, "tuwunel doesn't know the token"),
		}
	}

	Ok(())
}

pub(super) fn differs(
	(uses, expires): (u64, TokenExpires),
	have: &DatabaseTokenInfo,
) -> Option<String> {
	if have.uses != uses {
		return Some(format!("uses: tuwunel {}", have.uses));
	}

	if have.expires.max_uses != expires.max_uses {
		return Some(format!("max uses: tuwunel {:?}", have.expires.max_uses));
	}

	(have.expires.max_age != expires.max_age)
		.then(|| format!("expiry: tuwunel {:?}", have.expires.max_age))
}
