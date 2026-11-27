//! Synapse's `ip_range_whitelist` registration key, which ruma's
//! `Registration` drops: when present, the `as_token` is honoured only from
//! these networks. Registrations are kept as written so it survives restarts.

use std::{net::IpAddr, sync::Arc};

use ipnet::IpNet;
use ruma::api::appservice::Registration;
use serde::Deserialize;
use tuwunel_core::{Result, err, implement};

use super::{RegistrationInfo, Service};

#[derive(Deserialize)]
struct Extra {
	ip_range_whitelist: Option<Vec<String>>,
}

/// Registers a registration file's contents as written.
#[implement(Service)]
pub async fn register_appservice_yaml(&self, yaml: &str) -> Result {
	let info = self.registration_info_of_yaml(yaml.as_bytes())?;

	self.register_registration_info(info, yaml.to_owned())
		.await
}

/// A registration file's contents, keeping what `Registration` drops.
#[implement(Service)]
pub(super) async fn load_appservice_yaml(&self, yaml: &[u8]) -> Result {
	let info = self.registration_info_of_yaml(yaml)?;

	self.load_registration_info(info).await
}

#[implement(Service)]
fn registration_info_of_yaml(&self, yaml: &[u8]) -> Result<RegistrationInfo> {
	let registration: Registration = serde_yaml::from_slice(yaml)?;
	let mut info = RegistrationInfo::new(registration, self.services.globals.server_name())?;
	info.ip_range_whitelist = ip_range_whitelist(yaml)?;

	Ok(info)
}

/// The whitelist in a registration's YAML; a bare address is a one-address
/// network, as in Synapse.
fn ip_range_whitelist(yaml: &[u8]) -> Result<Option<Arc<[IpNet]>>> {
	let extra: Extra = serde_yaml::from_slice(yaml)?;

	extra
		.ip_range_whitelist
		.map(|ranges| ranges.iter().map(|range| parse(range)).collect())
		.transpose()
}

fn parse(range: &str) -> Result<IpNet> {
	range
		.parse::<IpNet>()
		.or_else(|_| range.parse::<IpAddr>().map(IpNet::from))
		.map_err(|e| err!(Config("ip_range_whitelist", "{range:?} is not a network: {e}")))
}

/// Whether `ip` may use a registration with this whitelist.
#[must_use]
pub fn allows(whitelist: Option<&[IpNet]>, ip: IpAddr) -> bool {
	let ip = ip.to_canonical();

	whitelist.is_none_or(|nets| nets.iter().any(|net| net.contains(&ip)))
}

#[cfg(test)]
mod tests {
	use super::{allows, ip_range_whitelist};

	#[test]
	fn whitelist_parses_networks_and_bare_addresses() {
		let yaml = b"id: x\nip_range_whitelist: [\"10.0.0.0/8\", \"127.0.0.1\", \"::1\"]\n";
		let nets = ip_range_whitelist(yaml)
			.expect("valid")
			.expect("present");
		let nets = Some(&*nets);

		assert!(allows(nets, "10.1.2.3".parse().expect("ip")));
		assert!(allows(nets, "127.0.0.1".parse().expect("ip")));
		assert!(allows(nets, "::ffff:127.0.0.1".parse().expect("ip")));
		assert!(allows(nets, "::1".parse().expect("ip")));
		assert!(!allows(nets, "127.0.0.2".parse().expect("ip")));
		assert!(!allows(nets, "192.168.0.1".parse().expect("ip")));
	}

	#[test]
	fn absent_whitelist_allows_everyone_and_garbage_is_refused() {
		assert!(
			ip_range_whitelist(b"id: x\n")
				.expect("valid")
				.is_none()
		);
		assert!(allows(None, "203.0.113.9".parse().expect("ip")));
		ip_range_whitelist(b"ip_range_whitelist: [\"nope\"]\n").unwrap_err();
	}
}
