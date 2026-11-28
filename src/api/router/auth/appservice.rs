use http::request::Parts;
use ipnet::IpNet;
use ruma::{OwnedDeviceId, OwnedUserId};
use tuwunel_core::{Err, Result, err};
use tuwunel_service::{
	Services,
	appservice::{RegistrationInfo, ip_allowed},
};

use super::{Auth, Request, Token};
use crate::router::client_ip::rate_limit_ip;

/// Synapse's `ip_range_whitelist`: from elsewhere the as_token is unknown, as
/// Synapse answers. The address is the rate limiter's: `ClientIp` reads a
/// forwarding header a loopback or trusted peer passes on, which the client
/// chose.
pub(super) fn appservice_ip_check(request: &Request, token: Token) -> Token {
	let Token::Appservice(info) = &token else {
		return token;
	};

	match whitelisted(&request.parts, info.ip_range_whitelist.as_deref()) {
		| true => token,
		| false => Token::Invalid,
	}
}

fn whitelisted(parts: &Parts, whitelist: Option<&[IpNet]>) -> bool {
	whitelist.is_none() || rate_limit_ip(parts).is_ok_and(|ip| ip_allowed(whitelist, ip))
}

pub(super) async fn auth_appservice(
	services: &Services,
	request: &Request,
	info: Box<RegistrationInfo>,
) -> Result<Auth> {
	let user_id = request
		.query
		.user_id
		.as_deref()
		.map(OwnedUserId::parse)
		.transpose()
		.map_err(|_| err!(Request(InvalidUsername("Username is invalid."))))?
		.unwrap_or_else(|| info.sender.clone());

	if !info.is_user_match(&user_id) {
		return Err!(Request(Exclusive("User is not in namespace.")));
	}

	// MSC4326: appservices may assert a device_id alongside user_id.
	let sender_device = request.query.device_id().map(OwnedDeviceId::from);

	if let Some(device_id) = sender_device.as_deref()
		&& !services
			.users
			.device_exists(&user_id, device_id)
			.await
	{
		return Err!(Request(InvalidParam("Unknown device for user.")));
	}

	Ok(Auth {
		sender_user: Some(user_id),
		sender_device,
		appservice_info: Some(*info),
		..Auth::default()
	})
}

#[cfg(test)]
mod tests {
	use std::net::SocketAddr;

	use axum::extract::ConnectInfo;
	use http::{Request, request::Parts};
	use ipnet::IpNet;
	use tuwunel_core::config::IpSource;

	use super::whitelisted;
	use crate::router::client_ip::ConfiguredIpSource;

	fn parts(peer: &str, source: Option<IpSource>, forwarded: Option<&str>) -> Parts {
		let peer: SocketAddr = peer.parse().expect("a socket address");
		let mut request = Request::builder().extension(ConnectInfo(peer));
		if let Some(source) = source {
			request = request.extension(ConfiguredIpSource(source));
		}
		if let Some(forwarded) = forwarded {
			request = request.header("X-Forwarded-For", forwarded);
		}

		request
			.body(())
			.expect("a request")
			.into_parts()
			.0
	}

	#[test]
	fn a_loopback_proxy_cannot_be_talked_into_the_whitelist() {
		let nets: Vec<IpNet> = vec!["10.0.0.0/8".parse().expect("a network")];
		let whitelist = Some(nets.as_slice());
		let source = Some(IpSource::RightmostXForwardedFor);

		let spoofed = parts("127.0.0.1:443", source, Some("10.0.0.5, 203.0.113.9"));
		assert!(!whitelisted(&spoofed, whitelist));

		let bridge = parts("127.0.0.1:443", source, Some("198.51.100.1, 10.0.0.5"));
		assert!(whitelisted(&bridge, whitelist));

		let unconfigured = parts("127.0.0.1:443", None, Some("10.0.0.5"));
		assert!(!whitelisted(&unconfigured, whitelist));
		assert!(whitelisted(&parts("10.1.2.3:443", None, None), whitelist));
		assert!(whitelisted(&unconfigured, None));
	}
}
