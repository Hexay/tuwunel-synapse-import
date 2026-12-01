use super::{Held, mode_refusal};

const STOPPED: Held = Held::Shadow { finished: false };
const FINISHED: Held = Held::Shadow { finished: true };

#[test]
fn a_stopped_shadow_continues_as_a_shadow_or_a_delta_only() {
	assert_eq!(mode_refusal(STOPPED, true, false), None);
	assert_eq!(mode_refusal(STOPPED, false, true), None);
	let plain = mode_refusal(STOPPED, false, false).expect("a plain run is refused");
	assert!(plain.contains("stopped partway"), "{plain}");
}

#[test]
fn a_finished_shadow_takes_only_a_delta() {
	assert_eq!(mode_refusal(FINISHED, false, true), None);
	assert!(mode_refusal(FINISHED, false, false).is_some());
	assert!(mode_refusal(FINISHED, true, false).is_some());
}

#[test]
fn a_delta_needs_a_shadow_and_a_shadow_a_new_database() {
	assert!(mode_refusal(Held::Nothing, false, true).is_some());
	assert!(mode_refusal(Held::Plain, false, true).is_some());
	assert!(mode_refusal(Held::Plain, true, false).is_some());
	assert_eq!(mode_refusal(Held::Nothing, true, false), None);
	assert_eq!(mode_refusal(Held::Nothing, false, false), None);
	assert_eq!(mode_refusal(Held::Plain, false, false), None);
}
