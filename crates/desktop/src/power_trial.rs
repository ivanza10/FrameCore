pub fn is_razer_cortex_plan(name: &str) -> bool {
    name.trim().eq_ignore_ascii_case("Razer Cortex Power Plan")
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Recovery {
    Restore,
    AlreadyRestored,
    PreserveCurrent,
}

pub fn recovery(current: u128, original: u128, applied: u128) -> Recovery {
    if current == original {
        Recovery::AlreadyRestored
    } else if current == applied {
        Recovery::Restore
    } else {
        Recovery::PreserveCurrent
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AutomaticAction {
    Start,
    Stop,
    NoChange,
}

pub fn automatic_action(
    enabled: bool,
    applied: bool,
    games_running: bool,
    suppressed: bool,
) -> AutomaticAction {
    let wanted = enabled && games_running && !suppressed;
    match (wanted, applied) {
        (true, false) => AutomaticAction::Start,
        (false, true) => AutomaticAction::Stop,
        _ => AutomaticAction::NoChange,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_the_public_cortex_plan_name_without_matching_other_plans() {
        assert!(is_razer_cortex_plan("Razer Cortex Power Plan"));
        assert!(is_razer_cortex_plan("  razer cortex power plan  "));
        assert!(!is_razer_cortex_plan("High performance"));
        assert!(!is_razer_cortex_plan("Backup of Razer Cortex Power Plan"));
    }

    #[test]
    fn boost_starts_only_after_consent_and_stops_after_the_last_game() {
        use AutomaticAction::*;
        assert_eq!(automatic_action(false, false, true, false), NoChange);
        assert_eq!(automatic_action(true, false, false, false), NoChange);
        assert_eq!(automatic_action(true, false, true, false), Start);
        assert_eq!(automatic_action(true, true, true, false), NoChange);
        assert_eq!(automatic_action(true, true, false, false), Stop);
        assert_eq!(automatic_action(true, false, true, true), NoChange);
        assert_eq!(automatic_action(false, true, true, false), Stop);
    }

    #[test]
    fn restores_only_the_scheme_set_by_the_trial() {
        assert!(matches!(recovery(20, 10, 20), Recovery::Restore));
        assert!(matches!(recovery(10, 10, 20), Recovery::AlreadyRestored));
        assert!(matches!(recovery(30, 10, 20), Recovery::PreserveCurrent));
    }
}
