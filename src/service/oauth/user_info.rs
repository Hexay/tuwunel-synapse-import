use serde::{Deserialize, Serialize};
use serde_json::Value;
use tuwunel_core::{Err, Result, utils::deserialize_lenient_bool};

use super::Provider;

/// Selection of userinfo response claims.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct UserInfo {
	/// Unique identifier number or login username. Usually a number on most
	/// services. We consider a concatenation of the `iss` and `sub` to be a
	/// universally unique identifier for some user/identity; we index that in
	/// `oauthidpsub_oauthid`.
	///
	/// Considered for user mxid only if none of the better fields are defined.
	/// `login` alias intended for github.
	#[serde(alias = "login")]
	pub sub: String,

	/// The login username we first consider when defined.
	pub preferred_username: Option<String>,

	/// The login username considered.
	pub username: Option<String>,

	/// The login username considered if none preferred.
	pub nickname: Option<String>,

	/// Full name.
	pub name: Option<String>,

	/// First name.
	pub given_name: Option<String>,

	/// Last name.
	pub family_name: Option<String>,

	/// Email address (`email` scope).
	pub email: Option<String>,

	/// Whether the provider verified `email`, false for any claim other than a
	/// boolean or its string spelling.
	#[serde(default, deserialize_with = "deserialize_lenient_bool")]
	pub email_verified: Option<bool>,

	/// URL to pfp (github/gitlab)
	pub avatar_url: Option<String>,

	/// URL to pfp (google)
	pub picture: Option<String>,
}

impl UserInfo {
	/// The email address the provider vouches for.
	///
	/// An `email_verified` claim decides when present. Without one, only a
	/// trusted provider vouches for the address it reports.
	#[inline]
	#[must_use]
	pub fn verified_email(&self, trusted: bool) -> Option<&str> {
		self.email
			.as_deref()
			.filter(|_| self.email_verified.unwrap_or(trusted))
	}

	/// Parses a userinfo or introspection response, taking `sub` from the
	/// provider's `subject_claim` when set.
	pub fn from_response(provider: &Provider, mut value: Value) -> Result<Self> {
		if let Some(claim) = provider.subject_claim.as_deref() {
			with_subject_claim(&mut value, claim)?;
		}

		Ok(serde_json::from_value(value)?)
	}
}

/// GitHub's `login` is `sub`'s alias, so it moves to `username` rather than
/// clash with the replaced `sub`.
fn with_subject_claim(value: &mut Value, claim: &str) -> Result {
	let Some(map) = value.as_object_mut() else {
		return Err!(Request(Unauthorized("userinfo is not an object")));
	};

	let subject = match map.get(claim) {
		| Some(Value::String(subject)) => subject.clone(),
		| Some(Value::Number(subject)) => subject.to_string(),
		| _ => return Err!(Request(Unauthorized("userinfo lacks the subject claim {claim:?}"))),
	};

	if let Some(login) = map.remove("login") {
		map.entry("username").or_insert(login);
	}

	map.insert("sub".to_owned(), Value::String(subject));
	Ok(())
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::{UserInfo, with_subject_claim};

	fn subject(mut value: serde_json::Value, claim: &str) -> UserInfo {
		with_subject_claim(&mut value, claim).expect("the claim is present");
		serde_json::from_value(value).expect("valid userinfo")
	}

	#[test]
	fn github_id_becomes_the_subject_and_login_the_username() {
		let info = subject(json!({"id": 583_231, "login": "octocat"}), "id");
		assert_eq!(info.sub, "583231");
		assert_eq!(info.username.as_deref(), Some("octocat"));
	}

	#[test]
	fn a_string_claim_replaces_sub() {
		let info = subject(json!({"sub": "opaque", "email": "a@b.c"}), "email");
		assert_eq!(info.sub, "a@b.c");
	}

	#[test]
	fn a_missing_or_structured_claim_is_refused() {
		with_subject_claim(&mut json!({"sub": "x"}), "id").unwrap_err();
		with_subject_claim(&mut json!({"id": {"n": 1}}), "id").unwrap_err();
	}
}
